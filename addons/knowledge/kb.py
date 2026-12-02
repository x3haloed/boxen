"""Optional Boxen knowledge service. SQLite owns publication and proposal state."""

import argparse
from contextlib import contextmanager
import heapq
import hmac
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import re
import sqlite3
import sys


class Rejected(ValueError):
    pass


LIMIT = 64 * 1024
STATES = {"current", "contested", "under_review", "rejected", "invalidated"}
LAYERS = {"evidence", "assertion", "interpretation"}
CHANGE_TYPES = {"new_evidence", "correction", "scope_decision", "retraction", "update"}

SCHEMA = """
CREATE TABLE IF NOT EXISTS books (
    id TEXT PRIMARY KEY, charter TEXT NOT NULL, revision INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS grants (
    book TEXT REFERENCES books(id), owner TEXT, propose INTEGER NOT NULL,
    PRIMARY KEY(book, owner)
);
CREATE TABLE IF NOT EXISTS changes (
    book TEXT REFERENCES books(id), owner TEXT, id TEXT, actor TEXT NOT NULL,
    delta TEXT NOT NULL, observed_revision INTEGER NOT NULL, disposition TEXT,
    PRIMARY KEY(book, owner, id)
);
CREATE TABLE IF NOT EXISTS revisions (
    book TEXT REFERENCES books(id), revision INTEGER, decision TEXT NOT NULL,
    PRIMARY KEY(book, revision)
);
CREATE TABLE IF NOT EXISTS claims (
    book TEXT REFERENCES books(id), id TEXT, revision INTEGER, document TEXT NOT NULL,
    PRIMARY KEY(book, id, revision)
);
CREATE TABLE IF NOT EXISTS links (
    book TEXT, id TEXT, target_book TEXT, target_id TEXT, relation TEXT,
    PRIMARY KEY(book,id,target_book,target_id,relation)
);
CREATE INDEX IF NOT EXISTS incoming ON links(target_book,target_id);
CREATE VIRTUAL TABLE IF NOT EXISTS search USING fts5(book UNINDEXED, id UNINDEXED, terms);
"""


def encode(value):
    return json.dumps(value, ensure_ascii=False, sort_keys=True, allow_nan=False)


def field(obj, name, size, *, optional=False):
    value = obj.get(name, "")
    if not isinstance(value, str) or len(value.encode()) > size or (not optional and not value.strip()):
        raise Rejected(f"{name} requires text up to {size} bytes")
    return value


def identifier(obj, name):
    value = field(obj, name, 100)
    if not re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9_.-]*", value):
        raise Rejected(f"{name} requires letters, digits, dots, hyphens or underscores")
    return value


def number(obj, name, default=None, minimum=0, maximum=2**53 - 1):
    value = obj.get(name, default)
    if type(value) is not int or not minimum <= value <= maximum:
        raise Rejected(f"{name} is outside its integer bounds")
    return value


def objects(obj, name, limit):
    values = obj.get(name, [])
    if not isinstance(values, list) or len(values) > limit or any(not isinstance(v, dict) for v in values):
        raise Rejected(f"{name} accepts up to {limit} objects")
    return values


@contextmanager
def connection(path):
    db = sqlite3.connect(path, timeout=3)
    try:
        db.row_factory = sqlite3.Row
        db.execute("PRAGMA foreign_keys=ON")
        yield db
    finally:
        db.close()


def latest(db, book, claim, revision=None):
    row = db.execute(
        """SELECT document FROM claims WHERE book=? AND id=?
           AND revision<=? ORDER BY revision DESC LIMIT 1""",
        (book, claim, revision if revision is not None else 2**53 - 1),
    ).fetchone()
    return json.loads(row["document"]) if row else None


def can_read(db, owner, book):
    return db.execute("SELECT propose FROM grants WHERE book=? AND owner=?", (book, owner)).fetchone()


def visible_claim(db, owner, claim):
    if claim is None:
        raise Rejected("Claim unavailable")
    return {
        **claim,
        "links": [ref for ref in claim["links"] if can_read(db, owner, ref["kb"])],
    }


def agent_operation(db, owner, actor, args):
    action = args.get("action")
    if action == "list":
        offset = number(args, "offset", 0)
        rows = db.execute(
            """SELECT b.id AS kb,b.charter,b.revision,g.propose FROM grants g JOIN books b ON b.id=g.book
               WHERE g.owner=? ORDER BY b.id LIMIT 17 OFFSET ?""", (owner, offset),
        ).fetchall()
        return {"knowledge_bases": [dict(row) for row in rows[:16]], "next_offset": offset + 16 if len(rows) > 16 else None}

    if action == "search":
        return search(db, owner, args)

    book = identifier(args, "kb")
    grant = can_read(db, owner, book)
    if grant is None:
        raise Rejected("Knowledge base unavailable")
    if action == "read":
        claim = identifier(args, "claim_id")
        revision = number(args, "revision", minimum=1) if "revision" in args else None
        result = latest(db, book, claim, revision)
        if revision is not None and result and result["revision"] != revision:
            raise Rejected("Claim revision unavailable")
        return visible_claim(db, owner, result)

    if action in {"propose", "proposal"}:
        key = identifier(args, "proposal_id")
        if action == "propose":
            if not grant["propose"]:
                raise Rejected("This knowledge base grants read access")
            delta = {name: field(args, name, size) for name, size in (
                ("title", 240), ("scope", 240), ("summary", 4000),
                ("source", 1000), ("change_type", 40),
            )}
            if delta["change_type"] not in CHANGE_TYPES:
                raise Rejected("Unknown change_type")
            if "claim_id" in args:
                delta["claim_id"] = identifier(args, "claim_id")
                if latest(db, book, delta["claim_id"]) is None:
                    raise Rejected("Target claim unavailable")
            observed = db.execute("SELECT revision FROM books WHERE id=?", (book,)).fetchone()[0]
            db.execute("INSERT OR IGNORE INTO changes VALUES(?,?,?,?,?,?,NULL)",
                       (book, owner, key, actor, encode(delta), observed))
        record = db.execute(
            "SELECT actor,delta,observed_revision,disposition FROM changes WHERE book=? AND owner=? AND id=?",
            (book, owner, key),
        ).fetchone()
        if record is None:
            raise Rejected("Proposal unavailable")
        if action == "propose" and (record["delta"] != encode(delta) or record["actor"] != actor):
            raise Rejected("Proposal ID already identifies a different submission")
        return {"kb": book, "proposal_id": key, "delta": json.loads(record["delta"]),
                "observed_revision": record["observed_revision"],
                "status": "resolved" if record["disposition"] else "pending",
                "disposition": json.loads(record["disposition"]) if record["disposition"] else None}
    raise Rejected("Unknown knowledge action")


def search(db, owner, args):
    query = field(args, "query", 500)
    terms = re.findall(r"[^\W_]+", query.lower())[:20]
    if not terms:
        raise Rejected("Search requires at least one term")
    books = args.get("kbs")
    if books is None:
        books = [identifier(args, "kb")]
    if not isinstance(books, list) or not 1 <= len(books) <= 16:
        raise Rejected("Search accepts one to sixteen KB IDs")
    books = list(dict.fromkeys(identifier({"kb": book}, "kb") for book in books))
    if any(not can_read(db, owner, book) for book in books):
        raise Rejected("Knowledge base unavailable")
    scope = field(args, "scope", 240, optional=True)
    limit = number(args, "limit", 6, minimum=1, maximum=10)
    # One FTS corpus per KB would duplicate schema and migrations. Scores here
    # use only the visible document itself, independent of other KBs' contents.
    terms = set(terms)
    match = " OR ".join(f'"{term}"' for term in sorted(terms))
    rows = db.execute(
        f"""SELECT c.document FROM search s JOIN claims c ON c.book=s.book AND c.id=s.id
            WHERE search MATCH ? AND s.book IN ({','.join('?' for _ in books)})
            AND c.revision=(SELECT max(revision) FROM claims WHERE book=s.book AND id=s.id)""",
        (match, *books),
    )
    def ranked():
        for row in rows:
            claim = json.loads(row["document"])
            if scope and claim["scope"] != scope:
                continue
            title = set(re.findall(r"[^\W_]+", claim["title"].lower()))
            body = set(re.findall(r"[^\W_]+", claim["body"].lower()))
            metadata = set(re.findall(r"[^\W_]+", (claim["scope"] + " " + " ".join(
                guard["condition"] for guard in claim["guards"])).lower()))
            score = sum(3 * (t in title) + 2 * (t in metadata) + (t in body) for t in terms)
            priority = 0 if claim["layer"] != "evidence" and claim["status"] in (
                "current", "contested", "under_review") else 1
            yield (-score, priority, claim["kb"], claim["claim_id"], claim)

    hits = heapq.nsmallest(limit + 1, ranked())
    cards = []
    for _, _, _, _, claim in hits[:limit]:
        card = visible_claim(db, owner, claim)
        card["body_excerpt"] = card.pop("body")[:640]
        cards.append(card)
    while len(encode(cards).encode()) > LIMIT:
        cards.pop()
    return {"hits": cards, "more_matches": len(hits) > len(cards)}


def publish(db, args):
    book = identifier(args, "kb")
    expected = number(args, "expected_revision")
    reason = field(args, "reason", 1000)
    row = db.execute("SELECT revision FROM books WHERE id=?", (book,)).fetchone()
    if row is None or row["revision"] != expected:
        raise Rejected("Knowledge base revision unavailable or changed")

    action = args.get("action")
    inputs = objects(args, "claims", 16)
    if any(identifier(claim, "claim_id").startswith("delta-") for claim in inputs):
        raise Rejected("The delta- claim ID prefix is reserved for retained proposal evidence")
    disposition = {"revision": expected + 1, "reason": reason}
    if action == "resolve":
        owner = identifier(args, "owner")
        key = identifier(args, "proposal_id")
        change = db.execute("SELECT delta,disposition FROM changes WHERE book=? AND owner=? AND id=?",
                            (book, owner, key)).fetchone()
        if change is None or change["disposition"]:
            raise Rejected("Pending proposal unavailable")
        outcome = args.get("outcome")
        if outcome not in ("accepted", "no_change", "declined") or (outcome == "accepted") != bool(inputs):
            raise Rejected("Accepted resolutions include claims; no-change and declined resolutions do not")
        disposition.update(outcome=outcome, owner=owner, proposal_id=key)
        if outcome != "declined":
            delta = json.loads(change["delta"])
            evidence_id = f"delta-{disposition['revision']}"
            inputs.append({"claim_id": evidence_id, "layer": "evidence", "status": "current",
                           "title": delta["title"], "scope": delta["scope"], "source": delta["source"],
                           "body": delta["summary"]})
            disposition["evidence_id"] = evidence_id
    elif not inputs:
        raise Rejected("Publication requires claims")

    documents = [prepare_claim(db, book, disposition["revision"], obj) for obj in inputs]
    ids = {doc["claim_id"] for doc in documents}
    if len(ids) != len(documents):
        raise Rejected("Duplicate claim in publication")
    if action == "resolve" and "evidence_id" in disposition:
        for doc in documents:
            if doc["layer"] != "evidence":
                ref = {"kb": book, "claim_id": disposition["evidence_id"], "relation": "evidence"}
                if ref not in doc["links"]:
                    doc["links"].append(ref)
    for doc in documents:
        cid = doc["claim_id"]
        db.execute("INSERT INTO claims VALUES(?,?,?,?)", (book, cid, doc["revision"], encode(doc)))
        db.execute("DELETE FROM links WHERE book=? AND id=?", (book, cid))
        db.execute("DELETE FROM search WHERE book=? AND id=?", (book, cid))
        terms = " ".join([doc["title"], doc["scope"], doc["body"]] +
                         [g["condition"] for g in doc["guards"]])
        db.execute("INSERT INTO search VALUES(?,?,?)", (book, cid, terms))
    for doc in documents:
        for ref in doc["links"]:
            target = latest(db, ref["kb"], ref["claim_id"], ref.get("revision"))
            if target is None or ("revision" in ref and target["revision"] != ref["revision"]):
                raise Rejected("Linked claim revision unavailable")
            if ref["relation"] == "evidence" and target["layer"] != "evidence":
                raise Rejected("Evidence links require evidence claims")
            db.execute("INSERT OR IGNORE INTO links VALUES(?,?,?,?,?)",
                       (book, doc["claim_id"], ref["kb"], ref["claim_id"], ref["relation"]))
    disposition["claims"] = [doc["claim_id"] for doc in documents]
    if action == "resolve":
        db.execute("UPDATE changes SET disposition=? WHERE book=? AND owner=? AND id=?",
                   (encode(disposition), book, owner, key))
    db.execute("INSERT INTO revisions VALUES(?,?,?)", (book, disposition["revision"], encode(disposition)))
    db.execute("UPDATE books SET revision=? WHERE id=?", (disposition["revision"], book))
    return disposition


def prepare_claim(db, book, revision, obj):
    cid = identifier(obj, "claim_id")
    layer, status = obj.get("layer"), obj.get("status")
    if not isinstance(layer, str) or not isinstance(status, str) or layer not in LAYERS or status not in STATES:
        raise Rejected("Unknown claim layer or status")
    prior = latest(db, book, cid)
    if prior and (prior["layer"] == "evidence" or prior["layer"] != layer):
        raise Rejected("Evidence is immutable and existing claim layers are fixed")
    if prior and prior["status"] == "rejected" and status not in ("rejected", "under_review"):
        raise Rejected("A rejected claim reopens under review")
    if layer == "evidence" and status != "current":
        raise Rejected("Evidence has current status; corrections are separate records")
    document = {"kb": book, "claim_id": cid, "layer": layer, "status": status, "revision": revision}
    for name, size in (("title", 240), ("scope", 240), ("body", 6000), ("source", 1000)):
        document[name] = field(obj, name, size, optional=name == "source" and layer != "evidence")
    guards = []
    for guard in objects(obj, "guards", 8):
        state = guard.get("state", "active")
        if state not in ("active", "violated", "retired"):
            raise Rejected("Unknown guard state")
        kind = guard.get("kind")
        if kind not in ("assumption", "reopen_on_violation"):
            raise Rejected("Unknown guard kind")
        guards.append({"kind": kind, "state": state, "condition": field(guard, "condition", 240)})
    document["guards"] = guards
    links = []
    for link in objects(obj, "links", 8):
        relation = link.get("relation")
        if relation not in ("citation", "evidence", "depends_on", "conflicts_with"):
            raise Rejected("Unknown link relation")
        ref = {"kb": identifier(link, "kb"), "claim_id": identifier(link, "claim_id"),
               "relation": relation}
        if "revision" in link:
            ref["revision"] = number(link, "revision", minimum=1)
        links.append(ref)
    document["links"] = links
    return document


def operator_operation(db, args):
    action = args.get("action")
    book = identifier(args, "kb")
    if action == "create":
        db.execute("INSERT INTO books(id,charter) VALUES(?,?)", (book, field(args, "charter", 1000)))
        return {"kb": book, "revision": 0}
    if action == "grant":
        owner = identifier(args, "owner")
        access = args.get("access")
        if access == "none":
            db.execute("DELETE FROM grants WHERE book=? AND owner=?", (book, owner))
        elif access in ("read", "propose"):
            db.execute("INSERT OR REPLACE INTO grants VALUES(?,?,?)", (book, owner, access == "propose"))
        else:
            raise Rejected("Unknown access")
        return {"kb": book, "access": access}
    if action == "dependents":
        claim = identifier(args, "claim_id")
        offset = number(args, "offset", 0)
        rows = db.execute(
            """SELECT book AS kb,id AS claim_id,relation FROM links
               WHERE target_book=? AND target_id=?
               ORDER BY book,id,relation LIMIT 33 OFFSET ?""", (book, claim, offset),
        ).fetchall()
        return {"dependents": [dict(row) for row in rows[:32]],
                "next_offset": offset + 32 if len(rows) > 32 else None}
    if action == "revision":
        revision = number(args, "revision", minimum=1)
        row = db.execute("SELECT decision FROM revisions WHERE book=? AND revision=?", (book, revision)).fetchone()
        if row is None:
            raise Rejected("Publication revision unavailable")
        return json.loads(row["decision"])
    if action == "pending":
        offset = number(args, "offset", 0)
        rows = db.execute(
            """SELECT owner,id AS proposal_id,actor,delta,observed_revision FROM changes WHERE book=? AND disposition IS NULL
               ORDER BY rowid LIMIT 17 OFFSET ?""", (book, offset),
        ).fetchall()
        return {"pending": [{**dict(row), "delta": json.loads(row["delta"])} for row in rows[:16]],
                "next_offset": offset + 16 if len(rows) > 16 else None}
    if action in ("publish", "resolve"):
        return publish(db, args)
    raise Rejected("Unknown operator action")


def transact(path, operation, *, write=False):
    with connection(path) as db, db:
        db.execute("BEGIN IMMEDIATE" if write else "BEGIN")
        return operation(db)


def decode(raw):
    if len(raw) > LIMIT:
        raise Rejected("Request exceeds its byte bound")
    result = json.loads(raw)
    if not isinstance(result, dict):
        raise Rejected("Request requires an object")
    return result


def serve(path, port, token):
    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_args):
            pass

        def setup(self):
            super().setup()
            self.connection.settimeout(4)

        def do_POST(self):
            try:
                supplied = self.headers.get("Authorization", "").encode("latin1")
                if self.path != "/agent" or not hmac.compare_digest(supplied, b"Bearer " + token):
                    self.send_error(403)
                    return
                size = int(self.headers.get("Content-Length", "-1"))
                if not 0 <= size <= LIMIT:
                    raise Rejected("Request exceeds its byte bound")
                request = decode(self.rfile.read(size))
                owner = identifier(request, "owner")
                actor = field(request, "actor", 240)
                args = request.get("args")
                if not isinstance(args, dict):
                    raise Rejected("Tool arguments require an object")
                result = transact(path, lambda db: agent_operation(db, owner, actor, args),
                                  write=args.get("action") == "propose")
                response = {"result": result}
            except (ValueError, UnicodeError, RecursionError) as exc:
                response = {"error": str(exc) if isinstance(exc, Rejected) else "Invalid knowledge request"}
            except sqlite3.Error:
                response = {"error": "Knowledge storage unavailable"}
            body = encode(response).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    with HTTPServer(("127.0.0.1", port), Handler) as server:
        server.serve_forever()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--db", required=True)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("init")
    commands.add_parser("operator", help="JSON operator request on stdin")
    server = commands.add_parser("serve")
    server.add_argument("--port", required=True, type=int)
    server.add_argument("--token-file", required=True)
    args = parser.parse_args()
    try:
        if args.command == "init":
            with connection(args.db) as db:
                db.execute("PRAGMA journal_mode=WAL")
                db.executescript(SCHEMA)
        elif args.command == "operator":
            request = decode(sys.stdin.buffer.read(LIMIT + 1))
            print(encode(transact(args.db, lambda db: operator_operation(db, request), write=request.get("action") not in ("pending", "revision", "dependents"))))
        else:
            with open(args.token_file, "rb") as secret:
                token = secret.read(129).strip()
            if not re.fullmatch(rb"[a-fA-F0-9]{64}", token):
                raise Rejected("Token file requires a 64-digit random hex token")
            serve(args.db, args.port, token)
    except (ValueError, OSError, sqlite3.Error) as exc:
        parser.exit(1, f"{exc}\n")


if __name__ == "__main__":
    main()
