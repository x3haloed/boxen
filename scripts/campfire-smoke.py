#!/usr/bin/env python3
"""Exercise one campfire through two real daemons and a controlled Codex runtime."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
import json
import pathlib
import secrets
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request

from smoke_helpers import PipeLines, fake_codex

root = pathlib.Path(__file__).resolve().parent.parent
binary = pathlib.Path(sys.argv[1] if len(sys.argv) > 1 else root / "target/release/boxen").resolve()
command = (["/bin/bash"] if binary.suffix == ".com" else []) + [str(binary)]


def ident():
    return secrets.token_hex(32)


def port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def eventually(probe, description):
    deadline = time.monotonic() + 12
    while time.monotonic() < deadline:
        value = probe()
        if value:
            return value
        time.sleep(0.08)
    raise AssertionError(description)


with tempfile.TemporaryDirectory(prefix="boxen-campfire-") as temporary, ExitStack() as cleanup:
    homes = [pathlib.Path(temporary) / name for name in ("one", "two")]
    listeners = [f"127.0.0.1:{port()}" for _ in homes]
    controls = [f"127.0.0.1:{port()}" for _ in homes]

    def cli(i, *args):
        return subprocess.check_output(command + ["--data-dir", str(homes[i]), *args], text=True, timeout=12).strip()

    keys = [cli(i, "identity") for i in range(2)]
    for i in range(2):
        cli(i, "trust", keys[1 - i], f"Fixture node {2 - i}", "--address", listeners[1 - i])
    tokens = []
    processes = []
    for i in range(2):
        log = cleanup.enter_context((pathlib.Path(temporary) / f"daemon-{i}.log").open("w+"))
        process = subprocess.Popen(command + ["--data-dir", str(homes[i]), "serve", "--listen",
            listeners[i], "--advertise", listeners[i], "--ui", controls[i], "--name",
            f"Fixture node {i + 1}", "--codex", str(fake_codex())],
            stdout=subprocess.PIPE, stderr=log, text=True)
        processes.append(process)

        def stop(process):
            if process.poll() is None:
                process.terminate()
                process.wait(timeout=10)

        cleanup.callback(stop, process)
        lines = PipeLines(process.stdout)
        info = [lines.get() for _ in range(3)]
        assert "Local controls:" in info[-1], info
        tokens.append(info[-1].split("#")[1].strip())

    def api(i, op, watch=False):
        request = urllib.request.Request(
            f"http://{controls[i]}/api/" + ("watch" if watch else "operation"),
            headers={"Authorization": f"Bearer {tokens[i]}", "Content-Type": "application/json"},
            data=json.dumps({"peer": keys[i], "request": op}).encode())
        reply = urllib.request.urlopen(request, timeout=15)
        if watch:
            return reply
        with reply:
            return json.load(reply)

    def camp(i, action="status", **args):
        return api(i, {"op": "campfire", "args": {"action": action, **args}})

    def reject(i, action, reason, **args):
        try:
            camp(i, action, **args)
        except urllib.error.HTTPError as error:
            assert reason in error.read().decode(), reason
        else:
            raise AssertionError(f"{action} unexpectedly succeeded")

    def resident(i, label):
        return api(i, {"op": "resident_create", "spec": {"id":ident(), "name":label,
            "cwd":temporary, "model":"fixture", "auto_activate":False}})["id"]

    def instance(i, label):
        definition = ident()
        api(i, {"op":"resident_definition", "args":{"action":"create", "spec":{
            "id":definition, "name":label, "cwd":temporary, "model":"fixture", "auto_activate":False}}})
        record = api(i, {"op":"resident_definition", "args":{"action":"instantiate", "spec":{
            "id":ident(), "definition_id":definition, "definition_revision":1}}})
        assert record["definition"]["id"] == definition
        return record["id"]

    def tool(i, resident, action, **args):
        run = ident()
        api(i, {"op":"resident_activate", "id":resident, "activation_id":run,
            "directions":"CAMPFIRE:" + json.dumps({"action":action, **args})})
        tool_result = None
        with api(i, {"id":run}, watch=True) as stream:
            for line in stream:
                batch = json.loads(line)
                for event in batch["events"]:
                    if event["kind"] == "resident_tool_result" and event["data"]["tool"] == "boxen_campfire":
                        tool_result = event["data"]["result"]
                    if event["kind"] == "resident_bridge_result" and event["data"]["tool"] == "boxen_campfire":
                        assert not event["data"]["result"]["isError"]
                        tool_result = json.loads(event["data"]["result"]["content"][0]["text"])
                if batch["done"]:
                    assert batch["snapshot"]["status"] == "completed", batch["snapshot"]["status"]
                    break
        assert tool_result is not None, "Campfire tool result was not observed"
        return tool_result

    guest_thread = ident()

    def guest(i, action, **args):
        run = guest_thread if not getattr(guest, 'started', False) else ident()
        request = {"op":"start","spec":{"id":run,"thread_id":guest_thread,"backend":"codex",
            "cwd":temporary,"model":"fixture","prompt":"CAMPFIRE_GUEST:" + json.dumps({"action":action, **args})}}
        api(i, request)
        guest.started = True
        result = None
        with api(i, {"id":run}, watch=True) as stream:
            for line in stream:
                batch = json.loads(line)
                for event in batch["events"]:
                    if event["kind"] == "resident_bridge_result" and event["data"]["tool"] == "boxen_campfire":
                        result = json.loads(event["data"]["result"]["content"][0]["text"])
                if batch["done"]:
                    assert batch["snapshot"]["status"] == "completed", batch
                    break
        assert result is not None
        return result

    def inbox(i, resident):
        return api(i, {"op":"resident_inbox", "id":resident})["messages"]

    def presented(i, resident, match):
        return eventually(lambda: next((message for message in inbox(i, resident)
            if match(message) and message["delivery"] == "presented"), None),
            "Campfire mail did not wake its recipient")

    first = resident(0, "Aster")
    second = resident(1, "Birch")
    instances = [instance(0, "Cedar"), instance(1, "Dogwood")]
    assert not camp(0)["enabled"] and not camp(1)["enabled"]
    reject(0, "join", "disabled", duration_seconds=10)
    assert camp(1, "set_enabled", enabled=True)["enabled"]
    reject(0, "join", "positive", duration_seconds=0)
    guest_host = 1 - keys.index(min(keys))
    assert guest(guest_host, "join", duration_seconds=5)["room"] is None
    assert "operator" in guest(guest_host, "set_enabled", enabled=False)["error"]

    # Two concurrent human requests use the same coordinator and the same room.
    with ThreadPoolExecutor(max_workers=2) as pool:
        joins = list(pool.map(lambda i: camp(i, "join", duration_seconds=60), range(2)))
    room = joins[0]["room"]["id"]
    assert all(join["room"]["id"] == room for join in joins)
    for i, target in enumerate((first, second)):
        invitation = presented(i, target, lambda m: m["subject"] == "A campfire has started")
        assert "Joining is optional" in invitation["body"] and "boxen_campfire" in invitation["body"]
        assert len([m for m in inbox(i, target) if m["subject"] == "A campfire has started"]) == 1

    # A runtime tool joins on the second node, sees its seat immediately,
    # and the first seated agent receives the second arrival as waking mail.
    eventually(lambda: all(r["status"] not in ("queued", "starting", "running")
        for i in range(2) for r in api(i, {"op":"list"})), "Invitation runs did not settle")
    for i, target in enumerate(instances):
        assert not inbox(i, target), "Definition instance received a start invitation"
        assert all(r["record"]["spec"].get("resident_id") != target for r in api(i, {"op":"list"})), (
            "Campfire start woke a definition instance")
    aster = tool(0, first, "join", duration_seconds=60)
    assert "Amber sparks" in aster["arrival_description"]
    assert "There are no expectations here" in aster["arrival_description"]
    birch = tool(1, second, "join", duration_seconds=60)
    assert "Aster is sitting" in birch["arrival_description"]
    arrival = presented(0, first, lambda m: m["subject"] == "Campfire arrival" and "Birch" in m["body"])
    assert "near right" in arrival["body"]
    camp(0, "leave", room_id=room)
    camp(0, "join", duration_seconds=60)
    presented(1, second, lambda m: m["subject"] == "Campfire arrival" and "human visitor" in m["body"])

    for i, target in enumerate(instances):
        joined = tool(i, target, "join", duration_seconds=60)
        assert joined["room"]["joined"] and "Amber sparks" in joined["arrival_description"]
    presented(0, instances[0], lambda m: m["subject"] == "Campfire arrival" and "Dogwood" in m["body"])

    body = "The sky looks clear tonight. ☄️"
    send = {"room_id":room, "id":ident(), "body":body}
    camp(0, "send", **send)
    camp(0, "send", **send)
    reject(0, "send", "different input", **{**send, "body":"changed"})
    for i, target in enumerate((first, second)):
        presented(i, target, lambda m: m["body"] == body)
        assert len([m for m in inbox(i, target) if m["body"] == body]) == 1
    eventually(lambda: all(r["status"] not in ("queued", "starting", "running")
        for i in range(2) for r in api(i, {"op":"list"})), "Message runs did not settle")
    agent_body = "A note from Birch."
    tool(1, second, "send", room_id=room, id=ident(), body=agent_body)
    presented(0, first, lambda m: m["body"] == agent_body and m["sender"]["id"] == second)
    transcript = camp(0)["room"]
    assert [message["body"] for message in transcript["messages"] if message["body"] in (body, agent_body)] == [body, agent_body]
    assert not camp(0, room_id=room, after=transcript["next_after"])["room"]["messages"]
    seated = guest(guest_host, "join", duration_seconds=60)["room"]
    assert seated["joined"] and any(seat["identity"].get("guest_thread") == guest_thread for seat in seated["seats"])
    assert any(post["body"] == agent_body for post in guest(guest_host, "status", room_id=room)["room"]["messages"])
    guest_body = "Hello from a guest thread."
    guest(guest_host, "send", room_id=room, id=ident(), body=guest_body)
    presented(0, first, lambda m: m["body"] == guest_body)
    assert not guest(guest_host, "leave", room_id=room)["room"]["joined"]

    camp(0, "set_enabled", enabled=False)
    assert camp(1) == {"enabled":False, "room":None}

    camp(0, "set_enabled", enabled=True)
    fresh = camp(0, "join", duration_seconds=60)["room"]["id"]
    assert fresh != room
    presented(1, second, lambda m: m["subject"] == "A campfire has started" and m["id"] != invitation["id"])
    eventually(lambda: all(r["status"] not in ("queued", "starting", "running")
        for r in api(1, {"op":"list"})), "The second invitation did not settle")
    tool(1, second, "join", duration_seconds=60)
    camp(0, "send", **{**send, "room_id":fresh})
    eventually(lambda: sum(m["body"] == body and m["delivery"] == "presented" for m in inbox(1, second)) == 2,
        "A post with the same ID in a new campfire was lost")
    camp(0, "set_enabled", enabled=False)
    camp(0, "set_enabled", enabled=True)
    camp(1, "join", duration_seconds=1.5)
    assert guest(guest_host, "join", duration_seconds=60)["room"]["joined"]
    eventually(lambda: camp(0)["room"] is None, "Last seat did not expire")
    for i, target in enumerate(instances):
        presented(i, target, lambda m: m["body"] == body)
        assert all(m["subject"] != "A campfire has started" for m in inbox(i, target))
    leader = keys.index(min(keys))
    stop(processes[leader])
    reject(1 - leader, "join", "unreachable", duration_seconds=10)
    print("PASS campfire singleton, standalone-only waking invitations, timed seats, matching arrival descriptions, "
          "human and resident messages, cursor replay, expiry, and unavailable coordinator")
