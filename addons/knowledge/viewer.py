"""Read-only, locally authenticated wiki for a Boxen knowledge database."""
import argparse
from contextlib import closing
from html import escape
from http.cookies import SimpleCookie
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
import hmac
import json
import re
import sqlite3
from urllib.parse import parse_qs, urlencode, urlsplit

from kb import Principal, Rejected, agent_operation, latest, machine_key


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


def index(db, book, offset):
    rows = db.execute(
        """SELECT c.document FROM claims c WHERE c.book=?
           AND c.revision=(SELECT max(revision) FROM claims WHERE book=c.book AND id=c.id)
           AND json_extract(c.document,'$.layer')!='evidence'
           ORDER BY json_extract(c.document,'$.title') COLLATE NOCASE,c.id LIMIT 21 OFFSET ?""",
        (book, offset),
    )
    return [json.loads(row["document"]) for row in rows]


def article(db, doc):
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
        target = latest(db, ref["kb"], ref["claim_id"], ref.get("revision"))
        if target is None:
            continue
        target_url = href(ref["kb"], claim=ref["claim_id"], **({"rev": ref["revision"]} if "revision" in ref else {}))
        internal = anchor(target_url, target["title"])
        if ref["relation"] in ("citation", "evidence"):
            sources.append((anchor(target["source"], target["title"]) + " · " + anchor(target_url, "Evidence note"))
                           if external(target["source"]) else internal)
        else:
            related.append(internal)
    for title, items in (("Sources", sources), ("Related claims", related)):
        if items:
            content += f'<h2>{title}</h2><ul class="sources">' + "".join(f"<li>{item}</li>" for item in items) + "</ul>"
    current = latest(db, book, doc["claim_id"])
    revision = f'Claim revision {doc["revision"]}'
    if current["revision"] != doc["revision"]:
        revision += " · " + anchor(href(book, claim=doc["claim_id"]), "Open current revision")
    return content + f'<p class="meta">{revision}</p>'


def render(db, principal, params):
    books = list(db.execute(
        "SELECT b.* FROM books b JOIN grants g ON g.book=b.id WHERE g.owner=? ORDER BY b.id",
        (principal.owner,),
    ))
    if not books:
        return "", '<h1>Knowledge</h1><p>No published knowledge bases are available to this owner.</p>'
    book = params.get("kb", [books[0]["id"]])[0]
    selected = next((b for b in books if b["id"] == book), None)
    if selected is None:
        raise Rejected("This knowledge base is unavailable.")
    def title_for(key):
        return " ".join(word.upper() if word.lower() in {"ux", "kb", "ui", "hci"} else word.title()
                        for word in re.split(r"[-_]", key))
    name = title_for(book)
    nav = ("".join(anchor(href(b["id"]), title_for(b["id"])) for b in books)
           if len(books) > 1 else anchor(href(book), "Topic index"))
    query = params.get("q", [""])[0].strip()
    search = (f'<form method="get" action="/" role="search"><input type="hidden" name="kb" value="{escape(book)}">'
              f'<label class="sr" for="q">Search {escape(name)}</label>'
              f'<input id="q" name="q" type="search" value="{escape(query)}" placeholder="Search {escape(name)}" maxlength="250">'
              '<button type="submit">Search</button></form>')
    claim = params.get("claim", [""])[0]
    if claim:
        rev = params.get("rev", [""])[0]
        args = {"action": "read", "kb": book, "claim_id": claim}
        if rev:
            args["revision"] = int(rev)
        doc = agent_operation(db, principal, args)
        return nav, f'<p>{anchor(href(book), name)} / Claim</p>' + search + article(db, doc)

    if query:
        results = agent_operation(db, principal, {"action":"search","kb":book,"query":query,"limit":10})
        docs = results["hits"]
        note = ('<p class="meta">Showing the top matches. A more specific search can narrow the results.</p>'
                if results["more_matches"] else "")
        title = f'<h1>Search results</h1><p class="intro">Matches for “{escape(query)}” in {escape(name)}.</p>'
    else:
        offset = int(params.get("offset", ["0"])[0])
        if not 0 <= offset <= 1_000_000:
            raise Rejected("This index page is unavailable.")
        page = index(db, book, offset)
        docs = page[:20]
        note = '<nav aria-label="Topic index pages">'
        if offset:
            note += anchor(href(book, offset=max(0, offset - 20)), "Previous topics") + "　"
        if len(page) > 20:
            note += anchor(href(book, offset=offset + 20), "More topics")
        note += "</nav>"
        title = f'<h1>{escape(name)}</h1><p class="intro">{escape(selected["charter"])}</p>'
    rows = "".join(f'<li>{anchor(href(book, claim=d["claim_id"]), d["title"])}'
                   f'<div class="meta">{label(d)}{" · Evidence" if d["layer"] == "evidence" else ""}</div></li>'
                   for d in docs)
    return nav, title + search + ('<h2>Topics</h2>' if not query else "") + (
        f'<ul class="topics">{rows}</ul>' if rows else "<p>No matching claims.</p>") + note


def serve(db_path, owner, token, port):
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
                with closing(sqlite3.connect(db_path.resolve().as_uri() + "?mode=ro", uri=True)) as db:
                    db.row_factory = sqlite3.Row
                    db.execute("BEGIN")
                    nav, body = render(db, Principal(owner, owner, owner, owner, False), params)
            except (Rejected, ValueError):
                self.respond(404, body='<h1>Page unavailable</h1><p>Check the KB, claim, revision, or search terms.</p>')
            except sqlite3.Error:
                self.respond(503, body="<h1>Knowledge is unavailable</h1><p>Retry after the local KB is available.</p>")
            else:
                self.respond(200, nav, body)

    with HTTPServer(("127.0.0.1", port), Handler) as server:
        server.serve_forever()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--db", required=True, type=Path)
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
    serve(arguments.db, owner, token, arguments.port)
