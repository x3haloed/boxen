#!/usr/bin/env python3
"""Exercise the viewer against a local KB and an authenticated Boxen peer."""
import argparse
from contextlib import ExitStack
from http.cookiejar import CookieJar
import json
from pathlib import Path
import secrets
import socket
import subprocess
import sys
import tempfile
import time
from urllib.error import HTTPError
from urllib.parse import urlencode
from urllib.request import HTTPCookieProcessor, ProxyHandler, build_opener

from smoke_helpers import PipeLines

ROOT = Path(__file__).resolve().parent.parent
ADDON = ROOT / "addons/knowledge"


def port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def stop(process):
    if process.poll() is None:
        process.terminate()
    process.wait(timeout=10)
    if process.stdout:
        process.stdout.close()


def wait_for(predicate):
    deadline = time.monotonic() + 12
    while time.monotonic() < deadline:
        try:
            if predicate():
                return
        except OSError:
            pass
        time.sleep(.05)
    raise AssertionError("Timed out waiting for service")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path, nargs="?", default=ROOT / "target/debug/boxen")
    binary = parser.parse_args().binary.resolve()
    command = (["/bin/bash"] if binary.suffix == ".com" else []) + [str(binary)]
    with tempfile.TemporaryDirectory(prefix="boxen-knowledge-viewer-") as temporary, ExitStack() as stack:
        base = Path(temporary)
        homes = [base / "reader", base / "host"]
        peer_ports, ui_ports = [port(), port()], [port(), port()]

        def cli(i, *args):
            return command + ["--data-dir", str(homes[i]), *args]

        keys = [subprocess.check_output(cli(i, "identity"), text=True).strip() for i in range(2)]
        for i in range(2):
            subprocess.run(cli(i, "trust", keys[1-i], ("Reader", "Remote KB")[1-i],
                               "--address", f"127.0.0.1:{peer_ports[1-i]}"), check=True)

        def kb(i, *args):
            return [sys.executable, str(ADDON / "kb.py"), "--db", str(base / f"kb{i}.sqlite"), *args]

        def operator(i, action, book="project", **args):
            subprocess.run(kb(i, "operator"), input=json.dumps({"action": action, "kb": book, **args}),
                           capture_output=True, text=True, timeout=10, check=True)

        for i in range(2):
            subprocess.run(kb(i, "init"), check=True)
            operator(i, "create", charter=f"Fixture charter {i}")
            operator(i, "grant", owner=keys[0], access="read")
        operator(1, "create", "private", charter="Private charter")
        claim = {"claim_id": "limit", "layer": "assertion", "status": "current", "scope": "Fixture systems",
                 "title": "Capacity limit"}
        source = {**claim, "claim_id": "source", "title": "Measured capacity", "layer": "evidence",
                  "source": "https://example.com/report", "body": "The measurement."}
        operator(0, "publish", expected_revision=0, reason="Local fixture",
                 claims=[{**claim, "body": "Local capacity is 3."}])
        links = [{"relation": "evidence", "kb": "project", "claim_id": "source", "revision": 1}]
        operator(1, "publish", expected_revision=0, reason="Remote fixture",
                 claims=[{**claim, "body": "Remote capacity was 7.", "links": links}, source])
        operator(1, "publish", expected_revision=1, reason="Update",
                 claims=[{**claim, "body": "Remote capacity is 9.", "links": links}])
        for start in (0, 12):
            operator(1, "publish", expected_revision=2 + start // 12, reason="Index pagination",
                     claims=[{**claim, "claim_id": f"topic-{n}", "title": f"Topic {n:02}", "body": "Fixture."}
                             for n in range(start, start + 12)])

        service_port, viewer_port = port(), port()
        service_token, viewer_token = secrets.token_hex(32), secrets.token_hex(32)
        (base / "service-token").write_text(service_token)
        (base / "viewer-token").write_text(viewer_token)
        (homes[1] / "knowledge-addon.json").write_text(json.dumps(
            {"port": service_port, "token": service_token}))
        def start_service():
            process = subprocess.Popen(kb(1, "serve", "--port", str(service_port),
                                          "--token-file", str(base / "service-token")))
            stack.callback(stop, process)
            return process

        service = start_service()
        for i in range(2):
            daemon = subprocess.Popen(cli(i, "serve", "--listen", f"127.0.0.1:{peer_ports[i]}",
                                          "--ui", f"127.0.0.1:{ui_ports[i]}"),
                                      stdout=subprocess.PIPE, text=True)
            stack.callback(stop, daemon)
            lines = PipeLines(daemon.stdout)
            assert "Local controls:" in [lines.get(15) for _ in range(3)][-1]

        viewer = subprocess.Popen([sys.executable, str(ADDON / "viewer.py"),
                                   "--db", str(base / "kb0.sqlite"), "--owner", keys[0],
                                   "--token-file", str(base / "viewer-token"), "--port", str(viewer_port),
                                   "--boxen-data-dir", str(homes[0]), "--boxen-ui-port", str(ui_ports[0])])
        stack.callback(stop, viewer)
        browser = build_opener(ProxyHandler({}), HTTPCookieProcessor(CookieJar()))
        url = f"http://127.0.0.1:{viewer_port}/"

        def page(path="", **params):
            try:
                with browser.open(url + path + ("?" + urlencode(params) if params else ""), timeout=10) as response:
                    return response.status, response.read().decode()
            except HTTPError as error:
                with error:
                    return error.code, error.read().decode()

        wait_for(lambda: page()[0] == 401)
        assert page("open/" + viewer_token)[0] == 200
        wait_for(lambda: "Project · Remote KB" in page()[1])
        assert "Local capacity is 3." in page(kb="project", claim="limit")[1]
        remote = {"kb": "project", "host": keys[1]}
        status, index = page(**remote)
        assert status == 200 and "More topics" in index and "Measured capacity" not in index, index
        assert "Topic 23" in page(**remote, offset=20)[1]
        assert "Capacity limit" in page(**remote, q="capacity")[1]
        status, article = page(**remote, claim="limit")
        assert status == 200 and "Remote capacity is 9." in article and "https://example.com/report" in article
        assert f"host={keys[1]}" in article and "rev=1" in article
        assert "Remote capacity was 7." in page(**remote, claim="limit", rev=1)[1]
        assert page(kb="private", host=keys[1])[0] == 404
        operator(1, "grant", owner=keys[0], access="none")
        assert page(**remote)[0] == 404
        operator(1, "grant", owner=keys[0], access="read")
        assert page(**remote)[0] == 200
        stop(service)
        assert page(**remote)[0] == 503
        assert "Local capacity is 3." in page(kb="project", claim="limit")[1]
        start_service()
        wait_for(lambda: "Remote capacity is 9." in page(**remote, claim="limit")[1])
    print("Knowledge viewer smoke passed")


if __name__ == "__main__":
    main()
