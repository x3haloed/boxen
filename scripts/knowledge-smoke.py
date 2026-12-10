#!/usr/bin/env python3
"""Exercise the optional knowledge service through a Boxen Codex MCP run."""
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
import urllib.request

from smoke_helpers import PipeLines, fake_codex, python_launcher


ROOT = Path(__file__).resolve().parent.parent
BINARY = Path(sys.argv[1] if len(sys.argv) > 1 else ROOT / "target/debug/boxen").resolve()
COMMAND = (["/bin/bash"] if BINARY.suffix == ".com" else []) + [str(BINARY)]


def free_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def stop(process):
    if process.poll() is None:
        process.terminate()
    process.wait(timeout=15)
    if process.stdout:
        process.stdout.close()


class MockEmbedServer(BaseHTTPRequestHandler):
    """Deterministic local OpenAI-compatible embeddings fixture for hybrid search verification."""
    fail = False

    def log_message(self, *_args):
        pass

    @staticmethod
    def _vec(text):
        low = text.lower()
        # 4-dim semantic toy space: [capacity/throughput, deploy/rollout, alerts/paging, generic]
        v = [
            1.0 if any(w in low for w in ("capacity", "limit", "throughput", "ceiling")) else 0.0,
            1.0 if any(w in low for w in ("deploy", "rollout", "staging")) else 0.0,
            1.0 if any(w in low for w in ("alert", "pager", "escalat")) else 0.0,
            0.05,
        ]
        return v

    def do_POST(self):
        if self.fail:
            self.send_error(503)
            return
        req = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        inputs = req.get("input", [])
        data = [{"index": i, "embedding": self._vec(txt)} for i, txt in enumerate(inputs)]
        body = json.dumps({"data": data}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


class Provider(BaseHTTPRequestHandler):
    def log_message(self, *_args):
        pass

    def do_POST(self):
        request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        assert any(tool["function"]["name"] == "boxen_knowledge" for tool in request["tools"])
        results = [msg for msg in request["messages"] if msg["role"] == "tool"]
        if results:
            delta = {"content": json.loads(results[-1]["content"])["body"]}
            finish = "stop"
        else:
            args = {"action": "read", "kb": "project", "claim_id": "limit"}
            delta = {"tool_calls": [{"index": 0, "id": "knowledge-read", "type": "function",
                                     "function": {"name": "boxen_knowledge", "arguments": json.dumps(args)}}]}
            finish = "tool_calls"
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        frame = {"id": "knowledge-fixture", "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]}
        self.wfile.write(f"data: {json.dumps(frame)}\n\ndata: [DONE]\n\n".encode())


with ExitStack() as stack:
    base = Path(stack.enter_context(tempfile.TemporaryDirectory(prefix="boxen-knowledge-"))).resolve()
    home = base / "boxen"
    kb = [sys.executable, str(ROOT / "addons/knowledge/kb.py"), "--db", str(base / "kb.sqlite")]
    subprocess.run(kb + ["init"], check=True)

    def operator(action, book="project", reject=False, **args):
        result = subprocess.run(kb + ["operator"], input=json.dumps({"action": action, "kb": book, **args}),
                                capture_output=True, text=True, timeout=10)
        if reject:
            assert result.returncode != 0, result.stdout
            return
        assert result.returncode == 0, result.stderr
        return json.loads(result.stdout)

    prefix = COMMAND + ["--data-dir", str(home)]
    owner = subprocess.check_output(prefix + ["identity"], text=True).strip()
    operator("create", charter="Synthetic deployment guidance")
    operator("create", "private", charter="Separate knowledge base")
    operator("grant", owner=owner, access="propose")
    operator("create", "related", charter="Shared design decisions")
    operator("grant", "related", owner=owner, access="read")
    evidence = {"claim_id": "measurement", "layer": "evidence", "status": "current",
                "scope": "production", "title": "Measured capacity", "body": "Capacity is 7.",
                "source": "fixture:measurement"}
    operator("publish", "private", expected_revision=0, reason="Separate source", claims=[evidence])
    limit = {"claim_id": "limit", "layer": "assertion", "status": "current", "scope": "production",
             "title": "Capacity limit", "body": "The limit is 7.",
             "links": [{"relation": "evidence", "kb": "project", "claim_id": "measurement"}]}
    limit["links"].append({"relation": "citation", "kb": "private", "claim_id": "measurement", "revision": 1})
    operator("publish", expected_revision=0, reason="Seed", claims=[evidence, limit])
    guide = {"claim_id": "runbook", "layer": "interpretation", "status": "current",
             "scope": "production", "title": "Capacity runbook", "body": "Check the capacity limit.",
             "links": [{"relation": "depends_on", "kb": "project", "claim_id": "limit", "revision": 1}]}
    operator("publish", "related", expected_revision=0, reason="Seed", claims=[guide])
    operator("publish", expected_revision=1, reason="Cannot rewrite evidence",
             claims=[{**evidence, "body": "Changed"}], reject=True)
    assert operator("dependents", claim_id="limit")["dependents"] == [
        {"kb": "related", "claim_id": "runbook", "relation": "depends_on"}]

    token = secrets.token_hex(32)
    key_file = base / "key"
    key_file.write_text(token)
    service_port, peer_port, ui_port = (free_port() for _ in range(3))
    def launch_service(*extra_args):
        process = subprocess.Popen(
            kb + ["serve", "--port", str(service_port), "--token-file", str(key_file), *extra_args]
        )
        stack.callback(stop, process)
        for _ in range(100):
            try:
                with socket.create_connection(("127.0.0.1", service_port), timeout=.1):
                    return process
            except OSError:
                time.sleep(.025)
        raise AssertionError("Knowledge service did not bind")

    service = launch_service()
    provider = stack.enter_context(HTTPServer(("127.0.0.1", 0), Provider))
    threading.Thread(target=provider.serve_forever, daemon=True).start()
    stack.callback(provider.shutdown)
    endpoints = base / "endpoints.json"
    endpoints.write_text(json.dumps({"knowledge": {
        "endpoint": f"http://127.0.0.1:{provider.server_port}/completions", "default_model": "fixture",
    }}))
    process = subprocess.Popen(prefix + ["serve", "--listen", f"127.0.0.1:{peer_port}",
                                        "--ui", f"127.0.0.1:{ui_port}", "--codex", str(fake_codex()),
                                        "--claude", str(python_launcher("fake-claude.py")),
                                        "--antigravity", str(python_launcher("fake-antigravity.py")),
                                        "--chat-endpoints", str(endpoints)],
                               stdout=subprocess.PIPE, text=True)
    stack.callback(stop, process)
    lines = PipeLines(process.stdout)
    startup = [lines.get(15) for _ in range(3)]
    assert "Local controls:" in startup[-1], startup
    control = (home / "control-token").read_text().strip()
    thread = secrets.token_hex(32)

    def api(packet):
        req = urllib.request.Request(f"http://127.0.0.1:{ui_port}/api/operation",
                                     data=json.dumps({"peer": owner, "request": packet}).encode(),
                                     headers={"Authorization": f"Bearer {control}", "Content-Type": "application/json"})
        with urllib.request.urlopen(req, timeout=15) as response:
            return json.load(response)

    def run(prompt, backend="codex", expected="WORK_INTERFACE_COMPLETE"):
        ident = secrets.token_hex(32)
        api({"op": "start", "spec": {"id": ident, "thread_id": thread if backend == "codex" else ident, "backend": backend,
                                    "cwd": str(base), "model": "fixture" if backend == "codex" else "",
                                    "prompt": prompt}})
        for _ in range(240):
            state = api({"op": "get", "id": ident})
            if state["status"] in ("completed", "failed", "interrupted", "cancelled"):
                assert state["status"] == "completed", state
                result = api({"op": "thread_result", "id": ident})
                assert result["response"] == expected, result
                return
            time.sleep(.05)
        raise AssertionError("Boxen run timed out")

    def codex(steps):
        run("WORK_INTERFACE:" + json.dumps(steps))

    def step(action, expect=None, error=False, **args):
        return {"tool": "boxen_knowledge", "args": {"action": action, **args},
                "expect": expect or {}, "error": error}

    config = home / "knowledge-addon.json"
    config.write_text(json.dumps({"port": service_port, "token": token}))
    proposal = {"kb": "project", "proposal_id": "recheck", "title": "New capacity measurement",
                "scope": "production", "summary": "Capacity is now 8.", "source": "fixture:recheck",
                "change_type": "correction"}
    codex([
        step("list", {"knowledge_bases.0.kb": "project", "knowledge_bases.1.kb": "related"}),
        step("scopes", {"kb": "project", "scopes.0.scope": "production", "scopes.0.active_count": 2},
             kb="project"),
        step("search", {"hits.0.kb": "project", "hits.0.claim_id": "limit", "limit_applied": 10,
                        "search_mode": "lexical_char4",
                        "hits.0.related.0.kb": "related", "hits.0.related.0.claim_id": "runbook"},
             kbs=["project", "related"], query="capacity limit", limit=40),
        step("search", error=True, kb="private", query="capacity"),
        step("read", {"body": "The limit is 7.", "links": [
            {"relation": "evidence", "kb": "project", "claim_id": "measurement"}]},
             kb="project", claim_id="limit"),
        step("propose", error=True, **{**proposal, "kb": "related"}),
        step("propose", {"status": "pending"}, **proposal),
        step("propose", {"status": "pending"}, **proposal),
        step("propose", error=True, **{**proposal, "summary": "Different change"}),
    ])
    assert len(operator("pending")["pending"]) == 1
    revised = {**limit, "body": "The limit is 8."}
    resolution = {"expected_revision": 1, "owner": owner, "proposal_id": "recheck",
                  "reason": "New measurement", "outcome": "accepted"}
    operator("resolve", **resolution, claims=[{**revised, "links": [
        {"relation": "citation", "kb": "private", "claim_id": "missing"}]}], reject=True)
    assert len(operator("pending")["pending"]) == 1
    operator("resolve", **resolution,
             claims=[{**revised, "status": "under_review", "impact": "reopen"}], reject=True)
    assert len(operator("pending")["pending"]) == 1
    result = operator("resolve", **resolution,
                      claims=[{**revised, "status": "under_review", "impact": "update"}])
    assert result["affected_claims"] == [{"claim_id": "limit", "action": "update"}]
    assert operator("revision", revision=2)["evidence_id"] == "delta-2"
    operator("publish", expected_revision=1, reason="Stale write", claims=[limit], reject=True)

    stop(service)
    service = launch_service()
    codex([
        step("propose", {"disposition.outcome": "accepted"}, **proposal),
        step("read", {"body": "The limit is 8."}, kb="project", claim_id="limit"),
        step("read", {"body": "The limit is 7."}, kb="project", claim_id="limit", revision=1),
        step("read", {"layer": "evidence", "source": "fixture:recheck"}, kb="project", claim_id="delta-2"),
    ])
    for backend in ("claude", "antigravity", "chat-completions:knowledge"):
        run("KNOWLEDGE_FIXTURE", backend=backend, expected="The limit is 8.")
    second = {**proposal, "proposal_id": "confirmation", "change_type": "new_evidence"}
    codex([step("propose", {"status": "pending"}, **second)])
    operator("resolve", **{**resolution, "expected_revision": 2, "proposal_id": "confirmation",
                           "outcome": "no_change", "reason": "Confirms existing limit"})
    codex([
        step("proposal", {"disposition.outcome": "no_change"}, kb="project", proposal_id="confirmation"),
        step("read", {"revision": 2}, kb="project", claim_id="limit"),
        step("read", {"layer": "evidence"}, kb="project", claim_id="delta-3"),
    ])

    # Verify two-mode include_historical, scope_prefix, scopes subscopes, and IDF-anchored long excerpts
    preamble = "General operational overview paragraph. " * 26  # > 1000 chars
    long_claim = {
        "claim_id": "deploy-cutover", "layer": "interpretation", "status": "current",
        "scope": "ops.deploy", "title": "Blue-green cutover checklist",
        "body": preamble + "DECISIVE_CUTOVER_RULE: drain connections for 90s before flipping ingress.",
    }
    stale_claim = {
        "claim_id": "legacy-limit", "layer": "assertion", "status": "invalidated",
        "scope": "production", "title": "Deprecated legacy capacity limit",
        "body": "Old limit was 3 workers; invalidated after cluster upgrade.",
    }
    ops_root = {
        "claim_id": "ops-overview", "layer": "assertion", "status": "current",
        "scope": "ops", "title": "Operations overview",
        "body": "Top-level operations policies.",
    }
    operator("publish", expected_revision=3, reason="Add scoped, long, and invalidated claims",
             claims=[long_claim, stale_claim, ops_root])
    codex([
        step("scopes", {"total_scopes": 2, "scopes.0.scope": "ops", "scopes.0.subscopes.0": "deploy"},
             kb="project", scope_prefix="ops"),
        step("search", {"hits.0.claim_id": "deploy-cutover"},
             kb="project", query="drain connections 90s", scope_prefix="ops"),
        # Default participant search excludes invalidated claims
        step("search", {"hits.0.claim_id": "limit"},
             kb="project", query="legacy capacity limit"),
        # include_historical=True surfaces invalidated claim while keeping active same-scope claim #1
        step("search", {"hits.0.claim_id": "limit", "hits.1.claim_id": "legacy-limit",
                        "hits.1.status": "invalidated"},
             kb="project", query="legacy capacity limit", include_historical=True),
    ])
    # Verify anchored excerpt includes the tail rule beyond 640 chars (via direct run output check)
    codex([{"tool": "boxen_knowledge",
            "args": {"action": "search", "kb": "project", "query": "DECISIVE_CUTOVER_RULE drain 90s"},
            "save": "anchored_search", "expect": {"hits.0.claim_id": "deploy-cutover"}}])
    anchored = json.loads((base / "work-interface-results.json").read_text())["anchored_search"]
    assert "DECISIVE_CUTOVER_RULE" in anchored["hits"][0]["body_excerpt"], anchored["hits"][0]
    assert all(nb["kb"] != "private" for nb in anchored["hits"][0].get("related", []))

    # Verify optional hybrid embeddings (openai_compat), reindex-embeddings, and graceful fallback
    embed_server = stack.enter_context(HTTPServer(("127.0.0.1", 0), MockEmbedServer))
    threading.Thread(target=embed_server.serve_forever, daemon=True).start()
    stack.callback(embed_server.shutdown)
    embed_flags = [
        "--embed-provider", "openai_compat",
        "--embed-model", "mock-embed-v1",
        "--embed-api-url", f"http://127.0.0.1:{embed_server.server_port}/v1/embeddings",
    ]
    reindex = subprocess.run(
        kb + ["reindex-embeddings", "--kb", "project", *embed_flags],
        capture_output=True, text=True, check=True, timeout=15,
    )
    reindex_out = json.loads(reindex.stdout)
    assert reindex_out["embedded"] >= 5 and reindex_out["failed"] == 0, reindex_out

    stop(service)
    service = launch_service(*embed_flags)
    # Pure semantic synonym query ("throughput ceiling") has zero lexical overlap with "Capacity limit"
    codex([
        step("search", {"search_mode": "hybrid", "hits.0.claim_id": "limit"},
             kb="project", query="throughput ceiling"),
    ])
    # When the embedding provider fails, search falls back cleanly to lexical_char4_fallback
    MockEmbedServer.fail = True
    codex([
        step("search", {"search_mode": "lexical_char4_fallback", "hits.0.claim_id": "limit"},
             kb="project", query="capacity limit"),
    ])

    config.unlink()
    # An enabled client that cached discovery still receives a dispatch error.
    codex([step("list", error=True)])
    print("Knowledge smoke passed through Codex, Claude, Antigravity, built-in inference, scopes, historical, anchored excerpts, and optional hybrid embeddings")
