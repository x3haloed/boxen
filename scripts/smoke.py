#!/usr/bin/env python3
"""Exercise the shipped CLI and local control surface using two real daemons."""
import json
import urllib.error
import urllib.request
from smoke_helpers import DaemonCluster

with DaemonCluster(prefix="boxen-smoke-") as cluster:
    keys, peers, uis, tokens = cluster.keys, cluster.peers, cluster.uis, cluster.tokens
    assert keys[0] != keys[1]

    for source, destination in [(0, 1), (1, 0)]:
        reply = json.loads(cluster.cli_out(source, "ping", f"127.0.0.1:{peers[destination]}",
                                           keys[destination], "hello from the other box 🐈"))
        assert reply["from"] == keys[destination]
        assert reply["message"] == "hello from the other box 🐈"
    print("PASS real CLI exchange in both directions")

    base = f"http://127.0.0.1:{uis[0]}"
    page = urllib.request.urlopen(base, timeout=5).read()
    assert b"Send test message" in page
    try:
        urllib.request.urlopen(base + "/api/status", timeout=5)
        raise AssertionError("unauthenticated status accepted")
    except urllib.error.HTTPError as error:
        assert error.code == 401
    headers = {"Authorization": "Bearer " + tokens[0], "Content-Type": "application/json"}
    request = urllib.request.Request(base + "/api/ping", headers=headers, data=json.dumps({
        "address": f"127.0.0.1:{peers[1]}", "peer": keys[1], "message": "from local controls"
    }).encode())
    assert json.load(urllib.request.urlopen(request, timeout=15))["message"] == "from local controls"
    request = urllib.request.Request(base + "/api/status", headers={**headers, "Host": "attacker.invalid"})
    try:
        urllib.request.urlopen(request, timeout=5)
        raise AssertionError("foreign host accepted")
    except urllib.error.HTTPError as error:
        assert error.code == 403
    print("PASS embedded controls, authenticated API, foreign-host rejection")

    cluster.stop(1)
    assert cluster.cli(0, "ping", f"127.0.0.1:{peers[1]}", keys[1], check=False).returncode != 0
    cluster.start(1)
    assert cluster.cli_out(1, "identity") == keys[1]
    cluster.cli(0, "ping", f"127.0.0.1:{peers[1]}", keys[1], "after restart")
    cluster.cli(1, "untrust", keys[0])
    assert cluster.cli(0, "ping", f"127.0.0.1:{peers[1]}", keys[1], "revoked", check=False).returncode != 0
    print("PASS unreachable peer, restart with retained pairing, live revocation")
