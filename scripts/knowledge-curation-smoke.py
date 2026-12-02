#!/usr/bin/env python3
"""Paired Boxen daemons, durable curator wake, review, delegation and remote reads."""
import argparse
from contextlib import ExitStack
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
from pathlib import Path
import secrets
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request

from smoke_helpers import PipeLines, fake_codex


ROOT = Path(__file__).resolve().parent.parent
CLAIM = {"claim_id": "worker-limit", "layer": "assertion", "status": "current",
         "scope": "production", "title": "Worker limit", "body": "Production has seven workers."}
GUIDE = {"claim_id": "rollout", "layer": "interpretation", "status": "current",
         "scope": "production", "title": "Rollout guidance", "body": "Roll out to seven workers.",
         "links": [{"kb": "deployment", "claim_id": "worker-limit", "relation": "depends_on"}]}
MONITOR = {"claim_id": "monitoring", "layer": "interpretation", "status": "current",
           "scope": "production", "title": "Monitoring budget", "body": "Alerts track the worker pool."}
CORRECTED = "Production has eight workers."
CORRECTED_GUIDE = "Roll out to eight workers."


def uid():
    return secrets.token_hex(32)


def port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def stop(process):
    if process.poll() is None:
        process.terminate()
    process.wait(timeout=10)


def eventually(action, explanation, seconds=40):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        result = action()
        if result:
            return result
        time.sleep(.15)
    raise AssertionError(explanation)


class CuratorProvider(BaseHTTPRequestHandler):
    """Fixture makes its decision from real queue, read and graph tool results."""

    def log_message(self, *_args):
        pass

    def do_POST(self):
        request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        assert any(t["function"]["name"] == "boxen_knowledge" for t in request["tools"])
        messages = request["messages"]
        last_input = max(i for i, m in enumerate(messages) if m["role"] == "user")
        results = [json.loads(m["content"]) for m in messages[last_input + 1:] if m["role"] == "tool"]
        args = {"kb": "deployment"}
        if not results:
            args["action"] = "queue"
        else:
            queue = results[0]
            assert queue["kb"] == "deployment", queue
            delta = queue["pending"][0] if queue["pending"] else None
            if delta and len(results) == 1:
                args.update(action="read", claim_id="worker-limit")
            elif delta and len(results) == 2 and delta["delta"]["change_type"] == "correction":
                assert results[1]["body"] == CLAIM["body"], results
                args.update(action="frontier", seeds=["worker-limit"], queries=["monitoring budget"])
            elif delta and len(results) == 3 and delta["delta"]["change_type"] == "correction":
                assert results[2]["graph_count"] == 1, results
                assert [hit["claim_id"] for hit in results[2]["hits"][:2]] == ["rollout", "monitoring"], results
                args.update(action="decide", submitter=delta["owner"], proposal_id=delta["proposal_id"],
                            decision_id=f"update-{queue['revision']}", expected_revision=queue["revision"],
                            outcome="accepted", reason="Production changed to eight workers. The linked rollout guidance changes with it.",
                            claims=[{**CLAIM, "body": CORRECTED, "impact": "update"},
                                    {**GUIDE, "body": CORRECTED_GUIDE, "impact": "update"}])
            elif delta and len(results) == 2:
                assert results[1]["body"] == CORRECTED, results
                args.update(action="decide", submitter=delta["owner"], proposal_id=delta["proposal_id"],
                            decision_id="confirmation", expected_revision=queue["revision"],
                            outcome="no_change", reason="The new measurement confirms the published limit.")
            else:
                if delta:
                    assert results[-1]["status"] in ("awaiting_review", "published"), results
                args = None
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        if args is None:
            delta, finish = {"content": "Curation finished."}, "stop"
        else:
            delta = {"tool_calls": [{"index": 0, "id": f"curation-{len(results)}",
                                     "type": "function", "function": {"name": "boxen_knowledge",
                                                                     "arguments": json.dumps(args)}}]}
            finish = "tool_calls"
        frame = {"id": "curation-fixture", "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]}
        self.wfile.write(f"data: {json.dumps(frame)}\n\ndata: [DONE]\n\n".encode())


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", nargs="?", type=Path, default=ROOT / "target/debug/boxen")
    parser.add_argument("--live-codex", help="An explicitly selected, already authenticated Codex executable")
    parser.add_argument("--model", default="")
    options = parser.parse_args()
    binary = options.binary.resolve()
    command = (["/bin/bash"] if binary.suffix == ".com" else []) + [str(binary)]

    with ExitStack() as stack:
        root = Path(stack.enter_context(tempfile.TemporaryDirectory(prefix="boxen-curation-"))).resolve()
        homes = [root / name for name in ("kb-host", "curator", "reader")]
        workspaces = [root / f"workspace-{i}" for i in range(3)]
        for workspace in workspaces:
            workspace.mkdir()
        peer_ports, ui_ports = [[port() for _ in homes] for _ in range(2)]
        addresses = [f"127.0.0.1:{p}" for p in peer_ports]
        provider = stack.enter_context(HTTPServer(("127.0.0.1", 0), CuratorProvider))
        threading.Thread(target=provider.serve_forever, daemon=True).start()
        stack.callback(provider.shutdown)
        endpoints = root / "endpoints.json"
        endpoints.write_text(json.dumps({"curator": {
            "endpoint": f"http://127.0.0.1:{provider.server_port}/completions", "default_model": "fixture",
        }}))

        def cli(index, *args):
            return subprocess.check_output(command + ["--data-dir", str(homes[index]), *args],
                                           timeout=25, text=True).strip()

        keys = [cli(i, "identity") for i in range(3)]
        for i in range(3):
            for j in range(3):
                if i != j:
                    cli(i, "trust", keys[j], homes[j].name)

        kb_command = [sys.executable, str(ROOT / "addons/knowledge/kb.py"), "--db", str(root / "kb.sqlite")]
        subprocess.run(kb_command + ["init"], check=True)

        def operator(action, reject=False, **args):
            request = {"action": action, "kb": "deployment", **args}
            result = subprocess.run(kb_command + ["operator"], input=json.dumps(request),
                                    capture_output=True, text=True, timeout=10)
            if reject:
                assert result.returncode != 0, result.stdout
                return result.stderr
            assert result.returncode == 0, result.stderr
            return json.loads(result.stdout)

        operator("create", charter="Production deployment knowledge.")
        operator("grant", owner=keys[2], access="propose")
        operator("publish", expected_revision=0, reason="Synthetic baseline", claims=[CLAIM, GUIDE, MONITOR])

        addon_port, addon_token = port(), uid()
        addon_key_file = root / "addon-key"
        addon_key_file.write_text(addon_token)
        config = homes[0] / "knowledge-addon.json"
        config.write_text(json.dumps({"port": addon_port, "token": addon_token}))

        def service(wake):
            args = ["--boxen-data-dir", str(homes[0]), "--boxen-ui-port", str(ui_ports[0])] if wake else []
            process = subprocess.Popen(kb_command + ["serve", "--port", str(addon_port),
                                                     "--token-file", str(addon_key_file), *args])
            stack.callback(stop, process)

            def listening():
                try:
                    with socket.create_connection(("127.0.0.1", addon_port), timeout=.2):
                        return True
                except OSError:
                    return False
            eventually(listening, "Knowledge service failed to bind", seconds=8)
            return process

        addon = service(wake=False)
        for i in range(3):
            daemon = subprocess.Popen(
                command + ["--data-dir", str(homes[i]), "serve", "--listen", addresses[i],
                           "--advertise", addresses[i], "--name", homes[i].name,
                           "--ui", f"127.0.0.1:{ui_ports[i]}",
                           "--codex", options.live_codex if i == 1 and options.live_codex else str(fake_codex()),
                           "--chat-endpoints", str(endpoints)],
                stdout=subprocess.PIPE, text=True,
            )
            stack.callback(daemon.stdout.close)
            stack.callback(stop, daemon)
            lines = PipeLines(daemon.stdout)
            startup = [lines.get(15) for _ in range(3)]
            assert "Local controls:" in startup[-1], startup

        for i in range(1, 3):
            cli(i, "ping", addresses[0], keys[0], "knowledge host discovery")
            cli(0, "ping", addresses[i], keys[i], "curator network discovery")

        def api(index, operation, destination=None):
            dest = index if destination is None else destination
            control = (homes[index] / "control-token").read_text().strip()
            packet = {"peer": keys[dest], "address": addresses[dest], "request": operation}
            request = urllib.request.Request(f"http://127.0.0.1:{ui_ports[index]}/api/operation",
                                             data=json.dumps(packet).encode(),
                                             headers={"Authorization": f"Bearer {control}", "Content-Type": "application/json"})
            with urllib.request.urlopen(request, timeout=30) as response:
                return json.load(response)

        resident = uid()
        api(1, {"op": "resident_create", "spec": {
            "id": resident, "name": "Deployment curator", "cwd": str(workspaces[1]),
            "backend": "codex" if options.live_codex else "chat-completions:curator",
            "model": options.model,
            "identity": (
                "You curate the deployment knowledge base. On a KB wake, inspect the queue on the named "
                "machine, the target assertion, and downstream claims. Process each actionable delta using "
                "the decide action, with a distinct decision ID and current revision. Where reliable evidence "
                "changes a claim, revise the claim and its local downstream guidance. If the evidence confirms "
                "current claims, record no_change. The reporting observations in this exercise are grounded "
                "synthetic measurements. For an eight-worker correction use the exact text 'Production has "
                "eight workers.' and 'Roll out to eight workers.' in the two claim bodies."
            ),
            "memory": "", "quota_bytes": 65536, "auto_activate": True,
        }})
        binding = {"machine": keys[1], "owner": keys[1], "resident": resident}
        operator("assign", **binding, policy="review")
        operator("grant", owner=keys[1], access="read")

        def discovered():
            peer_file = homes[2] / "peers" / f"{keys[0]}.json"
            return bool(json.loads(peer_file.read_text()).get("knowledge"))

        eventually(discovered, "Knowledge capability was not advertised to a peer")
        try:
            api(2, {"op": "knowledge", "owner": keys[1], "thread_id": resident, "resident": True,
                    "args": {"action": "queue", "kb": "deployment"}}, destination=0)
        except urllib.error.HTTPError as error:
            assert "assigned curator resident" in error.read().decode()
        else:
            raise AssertionError("A different execution peer inherited the curator binding")

        thread_id = uid()

        def step(action, expect=None, error=False, **args):
            return {"tool": "boxen_knowledge", "args": {"action": action, **args},
                    "expect": expect or {}, "error": error}

        def agent(index, steps, *, separate=False):
            run_id = uid()
            api(index, {"op": "start", "spec": {
                "id": run_id, "thread_id": thread_id if index == 2 and not separate else run_id, "cwd": str(workspaces[index]),
                "backend": "codex", "model": "fixture", "prompt": "WORK_INTERFACE:" + json.dumps(steps),
            }})

            def completed():
                state = api(index, {"op": "get", "id": run_id})
                if state["status"] in ("failed", "cancelled", "interrupted"):
                    raise AssertionError(f"Agent run ended {state['status']}")
                if state["status"] == "completed":
                    return api(index, {"op": "thread_result", "id": run_id})
            result = eventually(completed, "Agent work fixture did not complete", seconds=25)
            assert result["response"] == "WORK_INTERFACE_COMPLETE", result

        delta = {"kb": "deployment", "proposal_id": "correction", "title": "Worker count changed",
                 "scope": "production", "summary": "A current production measurement counted eight workers.",
                 "source": "fixture:production-count", "change_type": "correction", "claim_id": "worker-limit"}
        agent(2, [
            step("hosts", {"hosts.0.machine": keys[0]}),
            step("list", {"knowledge_bases.0.kb": "deployment"}),
            step("queue", error=True, kb="deployment"),
            step("propose", {"status": "pending"}, **delta),
            step("propose", {"status": "pending"}, **delta),
        ])
        pending = operator("pending")["pending"]
        assert len(pending) == 1 and pending[0]["wake"]["accepted"] == 0, pending
        stop(addon)
        service(wake=True)

        def awaiting_review():
            return next((r for r in operator("reviews")["reviews"] if r["status"] == "awaiting_review"), None)

        staged = eventually(awaiting_review, "Curator did not stage the remote delta", seconds=150 if options.live_codex else 55)
        assert staged["curator"] == [keys[1], keys[1], resident], staged
        inbox = api(1, {"op": "resident_inbox", "id": resident})
        wakes = [m for m in inbox["messages"] if m["source"].startswith("knowledge:")]
        assert len(wakes) == 1, wakes
        assert wakes[0]["sender"]["machine"] == keys[0]
        assert wakes[0]["sender"]["id"] != keys[0], wakes
        wake_id = wakes[0]["id"]
        activation_inputs = [
            event["data"]["text"]
            for journal in (homes[1] / "runs").glob("*/events.jsonl")
            for event in map(json.loads, journal.read_text().splitlines())
            if event["kind"] == "activation_input"
        ]
        envelopes = [json.loads(prompt.split("\n", 1)[1]) for prompt in activation_inputs]
        assert any({"id": wake_id, "source": "boxen_knowledge_wake"} in envelope["system_messages"]
                   for envelope in envelopes), envelopes
        agent(2, [
            step("proposal", {"status": "awaiting_review"}, kb="deployment", proposal_id="correction"),
            step("read", {"body": CLAIM["body"]}, machine=keys[0], kb="deployment", claim_id="worker-limit"),
        ])
        operator("publish", expected_revision=1, reason="Unrelated scope added",
                 claims=[{**CLAIM, "claim_id": "staging-count", "scope": "staging", "title": "Sandbox count"}])
        assert "revision" in operator("approve", reject=True, decision_id=staged["decision_id"])
        returned = operator("return_review", decision_id=staged["decision_id"], reason="KB revision advanced")
        assert returned["status"] == "returned"
        staged = eventually(awaiting_review, "Curator did not reassess the returned proposal",
                            seconds=150 if options.live_codex else 55)
        approval = operator("approve", decision_id=staged["decision_id"])
        assert approval == operator("approve", decision_id=staged["decision_id"])
        assert approval["disposition"]["revision"] == 3, approval
        if not options.live_codex:
            assert approval["disposition"]["affected_claims"] == [
                {"claim_id": "worker-limit", "action": "update"},
                {"claim_id": "rollout", "action": "update"},
            ], approval
        agent(2, [
            step("search", {"hits.0.title": "Worker limit"}, kb="deployment", query="worker limit"),
            step("read", {"body": CORRECTED}, kb="deployment", claim_id="worker-limit"),
            step("read", {"body": CORRECTED_GUIDE}, kb="deployment", claim_id="rollout"),
            step("read", {"body": CLAIM["body"]}, kb="deployment", claim_id="worker-limit", revision=1),
            step("proposal", {"disposition.outcome": "accepted"}, kb="deployment", proposal_id="correction"),
        ], separate=True)

        operator("assign", **binding, policy="delegate")
        agent(2, [step("propose", {"status": "pending"}, **{
            **delta, "proposal_id": "confirmation", "summary": "A subsequent production measurement confirms eight workers.",
            "source": "fixture:confirm-count", "change_type": "new_evidence",
        })])

        def published_confirmation():
            return next((r for r in operator("reviews")["reviews"]
                         if r["proposal"]["proposal_id"] == "confirmation" and r["status"] == "published"), None)

        resolved = eventually(published_confirmation, "Delegated curator did not record confirmation",
                              seconds=150 if options.live_codex else 55)
        assert resolved["disposition"]["outcome"] == "no_change", resolved
        agent(2, [
            step("proposal", {"disposition.outcome": "no_change"}, kb="deployment", proposal_id="confirmation"),
            step("read", {"revision": 3}, kb="deployment", claim_id="worker-limit"),
            step("read", {"source": "fixture:confirm-count"}, kb="deployment", claim_id="delta-4"),
        ])
        config.unlink()
        agent(2, [step("read", error=True, machine=keys[0], kb="deployment", claim_id="worker-limit")])
        eventually(lambda: not discovered(), "Knowledge capability was not withdrawn")
        print("Cross-peer proposal, retained wake, curator revision, review, delegated no-change and remote reads passed")


if __name__ == "__main__":
    main()
