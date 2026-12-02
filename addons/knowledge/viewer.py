"""Read-only local wiki for knowledge bases on this machine and Boxen peers."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing
from html import escape
from http.cookies import SimpleCookie
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
import hmac
import json
import re
import sqlite3
from urllib.error import HTTPError
from urllib.request import ProxyHandler, Request, build_opener
from urllib.parse import parse_qs, urlencode, urlsplit

from kb import NoRedirect, Principal, Rejected, agent_operation, machine_key


STYLE = """
:root{color-scheme:light;--paper:#fcfaf6;--ink:#222d2c;--muted:#56635c;--accent:#255c4b;--line:#dfdfd5}
*{box-sizing:border-box}body{margin:0;background:var(--paper);color:var(--ink);font:16px/1.6 system-ui,sans-serif}
a{color:var(--accent);text-underline-offset:.22em}a:hover{color:#112f26}
a:focus-visible,input:focus-visible,button:focus-visible{outline:3px solid #347953;outline-offset:4px}
header{border-bottom:1px solid var(--line)}header div,main{max-width:1040px;margin:auto;padding:1rem clamp(1rem,5vw,4rem)}
header div{display:flex;align-items:center;justify-content:space-between;flex-wrap:wrap;gap:.45rem 1rem}
.brand{font-family:Georgia,serif;font-weight:bold;font-size:1.23rem;text-decoration:none}header nav{display:flex;flex-wrap:wrap;gap:.3rem 1rem}
main{padding-top:clamp(1.4rem,5vw,3rem);padding-bottom:4rem}h1,h2,h3{font-family:Georgia,serif;line-height:1.16}
h1{font-size:clamp(2.2rem,6vw,3.7rem);font-weight:normal;margin:.45em 0 .36em;max-width:23ch}
h2{font-size:1.55rem;margin:1.65em 0 .55em}h3{font-size:1.27rem;margin:.25em 0}.intro,.body{max-width:72ch}
.intro,.meta,.scope,p.sources{color:var(--muted)}.intro,.body,p,label{overflow-wrap:anywhere}
form{display:flex;gap:.55rem;margin:1.35rem 0;max-width:42rem}input,button{font:inherit;padding:.58rem .85rem;border-radius:5px}
input{min-width:0;flex:1;background:white;border:1px solid #7b8880;color:var(--ink)}button{background:#285b4a;border:1px solid #285b4a;color:white;cursor:pointer}
.topics{list-style:none;padding:0;margin:0}.topics li{border-top:1px solid var(--line);padding:1rem 0;max-width:50rem}.topics a{font-weight:650;font-size:1.08rem}
.scope{border-left:3px solid #749480;padding:.1rem .85rem;margin:1.12rem 0}.body p{white-space:pre-wrap}
.sources{padding-left:1.15rem;overflow-wrap:anywhere}.sources li{margin:.6rem 0}.meta{font-size:.88rem}
.sr{position:absolute;width:1px;height:1px;overflow:hidden;clip-path:inset(50%)}.sr:focus{position:static;width:auto;height:auto;clip-path:none}
"""
STATUS = {"contested": "Contested", "under_review": "Under review",
          "rejected": "Rejected", "invalidated": "Invalidated"}


def href(book="", **fields):
    query = {**({"kb": book} if book else {}), **fields}
    return "/?" + urlencode(query) if query else "/"


def anchor(url, title):
    return f'<a href="{escape(url, quote=True)}">{escape(title)}</a>'


def external(url):
    try:
        parsed = urlsplit(url)
        return parsed.scheme in ("http", "https") and bool(parsed.hostname) and not parsed.username
    except ValueError:
        return False


def label(doc):
    state = STATUS.get(doc["status"])
    return escape(f'{state} · {doc["scope"]}' if state else doc["scope"])


class PeerUnavailable(Exception):
    pass


class PeerControl:
    def __init__(self, port, data_dir, owner):
        self.url = f"http://127.0.0.1:{port}/api/"
        self.data_dir = data_dir
        self.owner = owner

    def request(self, endpoint, packet=None):
        try:
            with (self.data_dir / "control-token").open() as secret:
                token = secret.read(129).strip()
            request = Request(self.url + endpoint, headers={
                "Authorization": "Bearer " + token, "Content-Type": "application/json",
            }, data=json.dumps(packet).encode() if packet is not None else None)
            transport = build_opener(ProxyHandler({}), NoRedirect())
            with transport.open(request, timeout=3) as response:
                limit = 256 * 1024
                body = response.read(limit + 1)
                if len(body) > limit:
                    raise PeerUnavailable
                return json.loads(body)
        except HTTPError as error:
            error.close()
            if error.code == 422:
                raise Rejected("The peer rejected the knowledge request.") from error
            raise PeerUnavailable from error
        except (OSError, ValueError) as error:
            raise PeerUnavailable from error

    def peers(self):
        status = self.request("status")
        if not isinstance(status, dict) or status.get("identity") != self.owner:
            raise PeerUnavailable
        return {p["key"]: p for p in status["peers"] if p.get("knowledge")}

    def read(self, peer, args):
        if args["action"] not in ("list", "search", "read"):
            raise Rejected("The viewer supports published information only.")
        if not peer["address"]:
            raise PeerUnavailable
        return self.request("operation", {
            "peer": peer["key"], "address": peer["address"],
            "request": {"op": "knowledge", "owner": self.owner, "thread_id": self.owner,
                        "resident": False, "args": args},
        })


def catalog(read):
    args = {"action": "list"}
    books = []
    while True:
        page = read(args)
        if not isinstance(page, dict) or not isinstance(page.get("knowledge_bases"), list):
            raise PeerUnavailable
        books.extend(page["knowledge_bases"])
        offset = page.get("next_offset")
        if offset is None:
            return books
        if type(offset) is not int or offset <= args.get("offset", 0):
            raise PeerUnavailable
        args["offset"] = offset


def discover(local, control):
    books = []
    notices = []
    unavailable = set()
    readers = {"": local} if local else {}
    hosts = {}
    if local:
        try:
            books.extend(("", book) for book in catalog(local))
        except (sqlite3.Error, PeerUnavailable):
            unavailable.add("")
            notices.append("The local knowledge database is unavailable.")
    if control:
        try:
            hosts = control.peers()
        except PeerUnavailable:
            unavailable.add(None)
            notices.append("Boxen peer discovery is unavailable.")
        else:
            def discover_peer(peer):
                def read(args):
                    return control.read(peer, args)
                try:
                    return read, catalog(read)
                except (PeerUnavailable, Rejected):
                    return read, None
            with ThreadPoolExecutor(max_workers=4) as pool:
                for (host, peer), (reader, found) in zip(hosts.items(), pool.map(discover_peer, hosts.values())):
                    readers[host] = reader
                    if found is None:
                        unavailable.add(host)
                        notices.append(f'{peer["label"] or "Boxen peer"} is unavailable.')
                    else:
                        books.extend((host, book) for book in found)
    return books, readers, hosts, notices, unavailable


def article(read, book_url, doc, pinned):
    book = doc["kb"]
    content = (f'<h1>{escape(doc["title"])}</h1><p class="scope">{label(doc)}</p>'
               '<section class="body" aria-labelledby="guidance"><h2 id="guidance">'
               + ("Evidence" if doc["layer"] == "evidence" else "What the KB says") + "</h2>"
               + "".join(f"<p>{escape(p.strip())}</p>"
                         for p in re.split(r"\n\s*\n", doc["body"]) if p.strip()) + "</section>")
    sources, related = [], []
    if doc["source"]:
        sources.append(anchor(doc["source"], doc["source"]) if external(doc["source"]) else escape(doc["source"]))
    for ref in doc["links"]:
        revision = {"revision": ref["revision"]} if "revision" in ref else {}
        try:
            target = read({"action": "read", "kb": ref["kb"], "claim_id": ref["claim_id"], **revision})
        except Rejected:
            continue
        target_url = book_url(ref["kb"], claim=ref["claim_id"],
                              **({"rev": ref["revision"]} if revision else {}))
        internal = anchor(target_url, target["title"])
        if ref["relation"] in ("citation", "evidence"):
            sources.append((anchor(target["source"], target["title"]) + " · " + anchor(target_url, "Evidence note"))
                           if external(target["source"]) else internal)
        else:
            related.append(internal)
    for title, items in (("Sources", sources), ("Related claims", related)):
        if items:
            content += f'<h2>{title}</h2><ul class="sources">' + "".join(f"<li>{item}</li>" for item in items) + "</ul>"
    revision = f'Claim revision {doc["revision"]}'
    if pinned:
        revision += " · " + anchor(book_url(book, claim=doc["claim_id"]), "Open latest revision")
    return content + f'<p class="meta">{revision}</p>'


def title_for(key):
    return " ".join(word.upper() if word.lower() in {"ux", "kb", "ui", "hci"} else word.title()
                    for word in re.split(r"[-_]", key))


def render(local, control, params):
    books, readers, hosts, notices, unavailable = discover(local, control)
    requested = params.get("kb", [""])[0]
    host = params.get("host", [""])[0]
    nav = "".join(anchor(href(b["kb"], **({"host": h} if h else {})),
                         title_for(b["kb"]) + (f' · {hosts[h]["label"] or "Boxen peer"}' if h else ""))
                  for h, b in books)
    notice = "".join(f'<p class="meta">{escape(message)}</p>' for message in notices)
    if not requested and books:
        host, first = books[0]
        requested = first["kb"]
    if not requested:
        return (503 if unavailable else 200), nav, (
            '<h1>Knowledge</h1><p>No knowledge bases are available to this owner.</p>' + notice)
    selected = next((b for h, b in books if h == host and b["kb"] == requested), None)
    if selected is None:
        code = 503 if host in unavailable or (host and None in unavailable) else 404
        return code, nav, "<h1>Knowledge base unavailable</h1>" + notice
    book = selected["kb"]
    read = readers[host]
    def book_url(key, **fields):
        return href(key, **({"host": host} if host else {}), **fields)
    name = title_for(book)
    query = params.get("q", [""])[0].strip()
    search = (f'<form method="get" action="/" role="search"><input type="hidden" name="kb" value="{escape(book)}">'
              + (f'<input type="hidden" name="host" value="{escape(host)}">' if host else "")
              + f'<label class="sr" for="q">Search {escape(name)}</label>'
              f'<input id="q" name="q" type="search" value="{escape(query)}" placeholder="Search {escape(name)}" maxlength="250">'
              '<button type="submit">Search</button></form>')
    claim = params.get("claim", [""])[0]
    if claim:
        rev = params.get("rev", [""])[0]
        args = {"action": "read", "kb": book, "claim_id": claim}
        if rev:
            args["revision"] = int(rev)
        doc = read(args)
        return 200, nav, notice + f'<p>{anchor(book_url(book), name)} / Claim</p>' + search + article(read, book_url, doc, bool(rev))

    if query:
        results = read({"action":"search","kb":book,"query":query,"limit":10})
        docs = results["hits"]
        note = ('<p class="meta">Showing the top matches. A more specific search can narrow the results.</p>'
                if results["more_matches"] else "")
        title = f'<h1>Search results</h1><p class="intro">Matches for “{escape(query)}” in {escape(name)}.</p>'
    else:
        offset = int(params.get("offset", ["0"])[0])
        if not 0 <= offset <= 1_000_000:
            raise Rejected("This index page is unavailable.")
        page = read({"action": "list", "collection": "topics", "kb": book, "offset": offset})
        if "topics" not in page:
            return 200, nav, notice + (
                f'<h1>{escape(name)}</h1><p class="intro">{escape(selected["charter"])}</p>' + search
                + "<p>This peer supports search. Its knowledge addon needs an update to show the topic index.</p>"
            )
        docs = page["topics"]
        note = '<nav aria-label="Topic index pages">'
        if offset:
            note += anchor(book_url(book, offset=max(0, offset - 20)), "Previous topics") + "　"
        if page["next_offset"] is not None:
            note += anchor(book_url(book, offset=page["next_offset"]), "More topics")
        note += "</nav>"
        title = f'<h1>{escape(name)}</h1><p class="intro">{escape(selected["charter"])}</p>'
    rows = "".join(f'<li>{anchor(book_url(book, claim=d["claim_id"]), d["title"])}'
                   f'<div class="meta">{label(d)}{" · Evidence" if d["layer"] == "evidence" else ""}</div></li>'
                   for d in docs)
    return 200, nav, notice + title + search + ('<h2>Topics</h2>' if not query else "") + (
        f'<ul class="topics">{rows}</ul>' if rows else "<p>No matching claims.</p>") + note


def serve(db_path, owner, token, port, control):
    cookie = "boxen_wiki"

    class Handler(BaseHTTPRequestHandler):
        def setup(self):
            self.request.settimeout(5)
            super().setup()

        def log_message(self, *_args):
            pass

        def respond(self, code, nav="", body="", **headers):
            self.send_response(code)
            for key, value in headers.items():
                self.send_header(key.replace("_", "-"), value)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Cache-Control", "no-store")
            self.send_header("Referrer-Policy", "no-referrer")
            self.send_header("X-Content-Type-Options", "nosniff")
            self.send_header("Content-Security-Policy",
                             "default-src 'none'; style-src 'unsafe-inline'; form-action 'self'; "
                             "base-uri 'none'; frame-ancestors 'none'")
            self.end_headers()
            self.wfile.write(('<!doctype html><html lang="en"><head><meta charset="utf-8">'
                              '<meta name="viewport" content="width=device-width,initial-scale=1">'
                              '<title>Boxen Knowledge</title><style>' + STYLE +
                              '</style></head><body><a class="sr" href="#content">Skip to content</a>'
                              '<header><div><a class="brand" href="/">Boxen Knowledge</a>'
                              '<nav aria-label="Knowledge bases">' + nav + '</nav></div></header>'
                              '<main id="content">' + body + '</main></body></html>').encode())

        def do_GET(self):
            if self.headers.get("Host") != f"127.0.0.1:{port}":
                return self.respond(403)
            path = urlsplit(self.path)
            if path.path.startswith("/open/") and hmac.compare_digest(path.path[6:].encode(), token.encode()):
                return self.respond(303, Location="/",
                                    Set_Cookie=f"{cookie}={token}; Path=/; HttpOnly; SameSite=Strict")
            cookies = SimpleCookie(self.headers.get("Cookie", ""))
            session = cookies.get(cookie)
            if session is None or not hmac.compare_digest(session.value.encode(), token.encode()):
                return self.respond(401, body="<h1>Knowledge</h1><p>Open the viewer from its local launcher.</p>")
            if path.path != "/":
                return self.respond(404, body="<h1>Page unavailable</h1>")
            try:
                params = parse_qs(path.query, max_num_fields=8)
                principal = Principal(owner, owner, owner, owner, False)

                with ExitStack() as resources:
                    db = None

                    def local(args):
                        nonlocal db
                        if db is None:
                            db = resources.enter_context(closing(sqlite3.connect(
                                db_path.resolve().as_uri() + "?mode=ro", uri=True)))
                            db.row_factory = sqlite3.Row
                            db.execute("BEGIN")
                        return agent_operation(db, principal, args)

                    code, nav, body = render(local if db_path else None, control, params)
            except (Rejected, ValueError):
                self.respond(404, body='<h1>Page unavailable</h1><p>Check the KB, claim, revision, or search terms.</p>')
            except (sqlite3.Error, PeerUnavailable):
                self.respond(503, body="<h1>Knowledge is unavailable</h1><p>Retry when the knowledge host is reachable.</p>")
            else:
                self.respond(code, nav, body)

    with HTTPServer(("127.0.0.1", port), Handler) as server:
        server.serve_forever()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--db", type=Path)
    parser.add_argument("--boxen-ui-port", type=int)
    parser.add_argument("--boxen-data-dir", type=Path)
    parser.add_argument("--owner", required=True)
    parser.add_argument("--token-file", required=True, type=Path)
    parser.add_argument("--port", type=int, default=42872)
    arguments = parser.parse_args()
    token = arguments.token_file.read_text().strip()
    if not re.fullmatch(r"[0-9a-f]{64}", token):
        parser.error("Token file must contain 64 lowercase hex digits")
    try:
        owner = machine_key({"owner": arguments.owner}, "owner")
    except Rejected as error:
        parser.error(str(error))
    if not 1 <= arguments.port <= 65535:
        parser.error("Port must be between 1 and 65535")
    if (arguments.boxen_ui_port is None) != (arguments.boxen_data_dir is None):
        parser.error("Peer browsing requires both --boxen-ui-port and --boxen-data-dir")
    control = None
    if arguments.boxen_ui_port is not None:
        if not 1 <= arguments.boxen_ui_port <= 65535:
            parser.error("Boxen control port must be between 1 and 65535")
        control = PeerControl(arguments.boxen_ui_port, arguments.boxen_data_dir, owner)
    if not arguments.db and not control:
        parser.error("Specify a local database, Boxen peer browsing, or both")
    serve(arguments.db, owner, token, arguments.port, control)
