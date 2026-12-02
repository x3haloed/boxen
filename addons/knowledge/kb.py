"""Optional Boxen knowledge service. SQLite owns publication and proposal state."""

import argparse
from contextlib import contextmanager
from dataclasses import dataclass
import hashlib
import heapq
import hmac
import itertools
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import re
import secrets
import sqlite3
import sys
import threading
import time
import urllib.error
import urllib.request
from pathlib import Path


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
CREATE TABLE IF NOT EXISTS curators (
    book TEXT PRIMARY KEY REFERENCES books(id), binding TEXT NOT NULL,
    machine TEXT NOT NULL, owner TEXT NOT NULL, resident TEXT NOT NULL, policy TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS decisions (
    book TEXT REFERENCES books(id), id TEXT, principal TEXT NOT NULL, payload TEXT NOT NULL,
    submitter TEXT NOT NULL, proposal_id TEXT NOT NULL, status TEXT NOT NULL,
    disposition TEXT, PRIMARY KEY(book,id)
);
CREATE UNIQUE INDEX IF NOT EXISTS one_review ON decisions(book,submitter,proposal_id)
    WHERE status='awaiting_review';
CREATE TABLE IF NOT EXISTS wakes (
    id TEXT PRIMARY KEY, book TEXT REFERENCES books(id), binding TEXT NOT NULL,
    submitter TEXT NOT NULL, proposal_id TEXT NOT NULL, attempt INTEGER NOT NULL DEFAULT 0,
    next_attempt INTEGER NOT NULL DEFAULT 0, accepted INTEGER NOT NULL DEFAULT 0,
    last_error TEXT,
    FOREIGN KEY(book,submitter,proposal_id) REFERENCES changes(book,owner,id)
);
CREATE INDEX IF NOT EXISTS due_wakes ON wakes(accepted,next_attempt);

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


@dataclass(frozen=True)
class Principal:
    owner: str
    machine: str
    actor: str
    host: str
    resident: bool


def grant(db, owner, book):
    return db.execute("SELECT propose FROM grants WHERE book=? AND owner=?", (book, owner)).fetchone()


def assigned_curator(db, principal, book):
    if not principal.resident:
        return None
    return db.execute(
        "SELECT * FROM curators WHERE book=? AND machine=? AND owner=? AND resident=?",
        (book, principal.machine, principal.owner, principal.actor),
    ).fetchone()


def access(db, principal, book):
    owner = grant(db, principal.owner, book)
    machine = owner if principal.machine in (principal.owner, principal.host) else grant(db, principal.machine, book)
    curator = assigned_curator(db, principal, book)
    if (owner is not None and machine is not None) or curator is not None:
        return {"read": True, "propose": bool(owner and machine and owner["propose"] and machine["propose"]),
                "curator": curator}
    return None


def visible_claim(db, principal, claim):
    if claim is None:
        raise Rejected("Claim unavailable")
    return {
        **claim,
        "links": [ref for ref in claim["links"] if access(db, principal, ref["kb"])],
    }


def agent_operation(db, principal, args):
    owner, actor = principal.owner, principal.actor
    action = args.get("action")
    if action == "list":
        if args.get("collection") == "topics":
            book = identifier(args, "kb")
            if not access(db, principal, book):
                raise Rejected("Knowledge base unavailable")
            offset = number(args, "offset", 0, maximum=1_000_000)
            rows = db.execute(
                """SELECT c.document FROM claims c WHERE c.book=?
                   AND c.revision=(SELECT max(revision) FROM claims WHERE book=c.book AND id=c.id)
                   AND json_extract(c.document,'$.layer')!='evidence'
                   ORDER BY json_extract(c.document,'$.title') COLLATE NOCASE,c.id LIMIT 21 OFFSET ?""",
                (book, offset),
            )
            topics = []
            for row in rows:
                doc = json.loads(row["document"])
                topics.append({key: doc[key] for key in ("claim_id", "title", "scope", "layer", "status")})
            return {"topics": topics[:20], "next_offset": offset + 20 if len(topics) > 20 else None}
        offset = number(args, "offset", 0)
        rows = db.execute(
            """SELECT b.id AS kb,b.charter,b.revision FROM books b
               WHERE EXISTS(SELECT 1 FROM grants g WHERE g.book=b.id AND g.owner=?)
               OR EXISTS(SELECT 1 FROM curators c WHERE c.book=b.id AND c.resident=?)
               ORDER BY b.id""", (owner, actor),
        )
        page = []
        skipped = 0
        for row in rows:
            rights = access(db, principal, row["kb"])
            if not rights:
                continue
            if skipped < offset:
                skipped += 1
                continue
            curator = rights["curator"]
            page.append({**dict(row), "propose": int(rights["propose"]),
                         "curation": curator["policy"] if curator else None})
            if len(page) == 17:
                break
        return {"knowledge_bases": page[:16], "next_offset": offset + 16 if len(page) > 16 else None}

    if action == "search":
        return search(db, principal, args)

    book = identifier(args, "kb")
    rights = access(db, principal, book)
    if rights is None:
        raise Rejected("Knowledge base unavailable")
    if action in ("queue", "dependents", "frontier", "decide"):
        if rights["curator"] is None:
            raise Rejected("This operation belongs to the assigned curator resident")
        if action == "queue":
            return pending(db, book, args, actionable=True)
        if action == "dependents":
            return dependents(db, book, args, principal)
        if action == "frontier":
            return frontier(db, principal, book, args)
        return record_decision(db, principal, book, rights["curator"], args)
    if action == "read":
        claim = identifier(args, "claim_id")
        revision = number(args, "revision", minimum=1) if "revision" in args else None
        result = latest(db, book, claim, revision)
        if revision is not None and result and result["revision"] != revision:
            raise Rejected("Claim revision unavailable")
        return visible_claim(db, principal, result)

    if action in {"propose", "proposal"}:
        key = identifier(args, "proposal_id")
        if action == "propose":
            if not rights["propose"]:
                raise Rejected("This knowledge base grants read access")
            delta = {name: field(args, name, size) for name, size in (
                ("title", 240), ("scope", 240), ("summary", 4000),
                ("source", 1000), ("change_type", 40),
            )}
            if delta["change_type"] not in CHANGE_TYPES:
                raise Rejected("Unknown change_type")
            if "evidence_text" in args:
                delta["evidence_text"] = field(args, "evidence_text", 5000)
                if len((delta["summary"] + delta["evidence_text"]).encode()) > 5900:
                    raise Rejected("Summary and source excerpt together exceed the evidence byte bound")
            if "claim_id" in args:
                delta["claim_id"] = identifier(args, "claim_id")
                if latest(db, book, delta["claim_id"]) is None:
                    raise Rejected("Target claim unavailable")
            observed = db.execute("SELECT revision FROM books WHERE id=?", (book,)).fetchone()[0]
            inserted = db.execute("INSERT OR IGNORE INTO changes VALUES(?,?,?,?,?,?,NULL)",
                                  (book, owner, key, actor, encode(delta), observed)).rowcount
            if inserted:
                assignment = db.execute("SELECT * FROM curators WHERE book=?", (book,)).fetchone()
                if assignment:
                    queue_wake(db, assignment, owner, key)
        record = db.execute(
            "SELECT actor,delta,observed_revision,disposition FROM changes WHERE book=? AND owner=? AND id=?",
            (book, owner, key),
        ).fetchone()
        if record is None:
            raise Rejected("Proposal unavailable")
        if action == "propose" and (record["delta"] != encode(delta) or record["actor"] != actor):
            raise Rejected("Proposal ID already identifies a different submission")
        review = db.execute(
            "SELECT 1 FROM decisions WHERE book=? AND submitter=? AND proposal_id=? AND status='awaiting_review'",
            (book, owner, key),
        ).fetchone()
        return {"kb": book, "proposal_id": key, "delta": json.loads(record["delta"]),
                "observed_revision": record["observed_revision"],
                "status": "resolved" if record["disposition"] else ("awaiting_review" if review else "pending"),
                "disposition": json.loads(record["disposition"]) if record["disposition"] else None}
    raise Rejected("Unknown knowledge action")


def search(db, principal, args):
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
    if any(not access(db, principal, book) for book in books):
        raise Rejected("Knowledge base unavailable")
    scope = field(args, "scope", 240, optional=True)
    limit = min(10, number(args, "limit", 6, minimum=1))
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
        card = visible_claim(db, principal, claim)
        card["body_excerpt"] = card.pop("body")[:640]
        cards.append(card)
    while len(encode(cards).encode()) > LIMIT:
        cards.pop()
    return {"hits": cards, "more_matches": len(hits) > len(cards), "limit_applied": limit}


def frontier(db, principal, book, args):
    """Explore indexed consequences and separately search for unlinked ones."""
    seeds, queries = args.get("seeds", []), args.get("queries", [])
    if not isinstance(seeds, list) or not 1 <= len(seeds) <= 6:
        raise Rejected("Frontier accepts one to six affected claim IDs")
    if not isinstance(queries, list) or len(queries) > 4:
        raise Rejected("Frontier accepts up to four downstream queries")
    seeds = tuple(dict.fromkeys(identifier({"id": cid}, "id") for cid in seeds))
    if any(latest(db, book, cid) is None for cid in seeds):
        raise Rejected("Frontier seed unavailable")

    seen = set(seeds)
    pending = list(seeds)
    graph = []
    clipped = False
    for _ in range(4):
        next_layer = []
        for cid in pending:
            rows = db.execute(
                """SELECT id FROM links WHERE target_book=? AND target_id=?
                   AND book=? AND relation='depends_on' ORDER BY id LIMIT 25""", (book, cid, book),
            ).fetchall()
            if len(rows) == 25:
                clipped = True
            for row in rows[:24]:
                target = row["id"]
                if target in seen:
                    continue
                if len(graph) == 12:
                    clipped = True
                    break
                seen.add(target)
                next_layer.append(target)
                doc = visible_claim(db, principal, latest(db, book, target))
                doc["body_excerpt"] = doc.pop("body")[:640]
                graph.append(doc)
        if not next_layer or len(graph) == 12:
            break
        pending = next_layer

    waves = [search(db, principal, {"kb": book, "query": q, "limit": 6})["hits"] for q in queries]
    hits = list(graph)
    for rank in range(6):
        for wave in waves:
            if rank >= len(wave) or wave[rank]["claim_id"] in seen:
                continue
            doc = wave[rank]
            seen.add(doc["claim_id"])
            hits.append(doc)
            if len(hits) >= 20:
                break
        if len(hits) >= 20:
            break
    count = len(hits)
    while len(encode(hits).encode()) > LIMIT:
        hits.pop()
    return {"hits": hits, "graph_count": min(len(graph), len(hits)),
            "graph_clipped": clipped or len(hits) < len(graph),
            "search_clipped": count >= 20 or len(hits) < count}


def stated_impacts(db, book, inputs):
    """Validate a curator's stated action against the intended state transition."""
    if not any("impact" in obj for obj in inputs):
        return None
    impacts = []
    for obj in inputs:
        cid = identifier(obj, "claim_id")
        prior = latest(db, book, cid)
        action = obj.get("impact")
        status = obj.get("status")
        if action == "reopen":
            valid = prior is not None and prior["status"] == "rejected" and status == "under_review"
        elif action == "flag_conflict":
            valid = prior is not None and status == "contested"
        elif action == "invalidate":
            valid = prior is not None and status == "invalidated"
        elif action == "update":
            valid = status not in ("invalidated", "contested") and (
                prior is None or prior["status"] != "rejected" or status != "under_review")
        else:
            valid = False
        if not valid:
            raise Rejected(f"Claim {cid} needs an impact consistent with its prior and proposed status")
        impacts.append({"claim_id": cid, "action": action})
    return impacts


def publish(db, args, *, decision_id=None):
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
        impacts = stated_impacts(db, book, inputs)
        if impacts is not None:
            disposition["affected_claims"] = impacts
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
            body = delta["summary"]
            if "evidence_text" in delta:
                body += "\n\nSubmitted source excerpt:\n" + delta["evidence_text"]
            inputs.append({"claim_id": evidence_id, "layer": "evidence", "status": "current",
                           "title": delta["title"], "scope": delta["scope"], "source": delta["source"],
                           "body": body})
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
                # Prior versions retain their generated evidence links. The
                # latest version carries the newest and any explicit references.
                doc["links"] = [link for link in doc["links"]
                                if not (link["relation"] == "evidence" and link["kb"] == book
                                        and link["claim_id"].startswith("delta-") and "revision" not in link)]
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
        if decision_id:
            disposition["decision_id"] = decision_id
        db.execute("UPDATE changes SET disposition=? WHERE book=? AND owner=? AND id=?",
                   (encode(disposition), book, owner, key))
        db.execute("""UPDATE decisions SET status='superseded'
                      WHERE book=? AND submitter=? AND proposal_id=? AND status='awaiting_review' AND id!=?""",
                   (book, owner, key, decision_id or ""))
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
    for guard in objects(obj, "guards", 8) if "guards" in obj or not prior else prior["guards"]:
        state = guard.get("state", "active")
        if state not in ("active", "violated", "retired"):
            raise Rejected("Unknown guard state")
        kind = guard.get("kind")
        if kind not in ("assumption", "reopen_on_violation"):
            raise Rejected("Unknown guard kind")
        guards.append({"kind": kind, "state": state, "condition": field(guard, "condition", 240)})
    document["guards"] = guards
    links = []
    for link in objects(obj, "links", 8) if "links" in obj or not prior else prior["links"]:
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


def machine_key(obj, name):
    key = field(obj, name, 64)
    if not re.fullmatch(r"[a-f0-9]{64}", key):
        raise Rejected(f"{name} requires a Boxen identity")
    return key


def queue_wake(db, assignment, owner, proposal_id, retry=""):
    material = [assignment["book"], assignment["binding"], owner, proposal_id, retry]
    wake_id = hashlib.sha256(encode(material).encode()).hexdigest()
    db.execute("INSERT OR IGNORE INTO wakes(id,book,binding,submitter,proposal_id) VALUES(?,?,?,?,?)",
               (wake_id, *material[:4]))


def assign(db, book, args):
    machine, owner, resident = (machine_key(args, name) for name in ("machine", "owner", "resident"))
    policy = args.get("policy", "review")
    if policy not in ("review", "delegate"):
        raise Rejected("Curator policy is review or delegate")
    old = db.execute("SELECT * FROM curators WHERE book=?", (book,)).fetchone()
    if old and (old["machine"], old["owner"], old["resident"], old["policy"]) == (machine, owner, resident, policy):
        return dict(old)
    db.execute("INSERT OR REPLACE INTO curators VALUES(?,?,?,?,?,?)",
               (book, secrets.token_hex(16), machine, owner, resident, policy))
    assignment = db.execute("SELECT * FROM curators WHERE book=?", (book,)).fetchone()
    for row in pending_rows(db, book, actionable=True):
        queue_wake(db, assignment, row["owner"], row["id"])
    return dict(assignment)


def pending_rows(db, book, actionable):
    return db.execute(
        """SELECT c.*,d.id AS review_id FROM changes c
           LEFT JOIN decisions d ON d.book=c.book AND d.submitter=c.owner AND d.proposal_id=c.id
             AND d.status='awaiting_review'
           WHERE c.book=? AND c.disposition IS NULL AND (?=0 OR d.id IS NULL)
           ORDER BY c.rowid""", (book, actionable),
    )


def latest_return(db, book, owner, proposal):
    returned = db.execute(
        """SELECT id,disposition FROM decisions WHERE book=? AND submitter=? AND proposal_id=?
           AND status='returned' ORDER BY rowid DESC LIMIT 1""", (book, owner, proposal),
    ).fetchone()
    return {"decision_id": returned["id"], **json.loads(returned["disposition"])} if returned else None


def pending(db, book, args, actionable=False):
    offset = number(args, "offset", 0)
    revision = db.execute("SELECT revision FROM books WHERE id=?", (book,)).fetchone()
    if revision is None:
        raise Rejected("Knowledge base unavailable")
    page = []
    for index, row in enumerate(pending_rows(db, book, actionable)):
        if index < offset:
            continue
        wake = db.execute(
            """SELECT w.id,w.accepted,w.attempt,w.last_error FROM wakes w JOIN curators k ON k.book=w.book AND k.binding=w.binding
               WHERE w.book=? AND w.submitter=? AND w.proposal_id=? ORDER BY w.rowid DESC LIMIT 1""",
            (book, row["owner"], row["id"]),
        ).fetchone()
        page.append({
            "owner": row["owner"], "proposal_id": row["id"], "actor": row["actor"],
            "delta": json.loads(row["delta"]), "observed_revision": row["observed_revision"],
            "review_id": row["review_id"], "wake": dict(wake) if wake else None,
            "returned_review": latest_return(db, book, row["owner"], row["id"]),
        })
        if len(page) == 17:
            break
    size = min(16, len(page))
    while len(encode(page[:size]).encode()) > LIMIT:
        size -= 1
    return {"kb": book, "revision": revision[0], "pending": page[:size],
            "next_offset": offset + size if len(page) > size else None}


def dependents(db, book, args, principal=None):
    claim = identifier(args, "claim_id")
    offset = number(args, "offset", 0)
    rows = db.execute(
        """SELECT book AS kb,id AS claim_id,relation FROM links
           WHERE target_book=? AND target_id=? ORDER BY book,id,relation""", (book, claim),
    )
    matches = (dict(row) for row in rows if principal is None or access(db, principal, row["kb"]))
    page = list(itertools.islice(matches, offset, offset + 33))
    return {"dependents": page[:32], "next_offset": offset + 32 if len(page) > 32 else None}


def actionable_change(db, book, owner, proposal):
    row = db.execute(
        """SELECT c.* FROM changes c WHERE c.book=? AND c.owner=? AND c.id=? AND c.disposition IS NULL
           AND NOT EXISTS(SELECT 1 FROM decisions d WHERE d.book=c.book AND d.submitter=c.owner
                          AND d.proposal_id=c.id AND d.status='awaiting_review')""",
        (book, owner, proposal),
    ).fetchone()
    if row is None:
        raise Rejected("An actionable pending proposal is unavailable")
    return row


def decision_view(row):
    return {"kb": row["book"], "decision_id": row["id"], "status": row["status"],
            "disposition": json.loads(row["disposition"]) if row["disposition"] else None}


def record_decision(db, principal, book, assignment, args):
    key = identifier(args, "decision_id")
    owner, proposal_id = machine_key(args, "submitter"), identifier(args, "proposal_id")
    principal_id = encode([principal.machine, principal.owner, principal.actor])
    resolution = {
        "action": "resolve", "kb": book, "owner": owner, "proposal_id": proposal_id,
        "expected_revision": number(args, "expected_revision"), "outcome": field(args, "outcome", 40),
        "reason": field(args, "reason", 1000), "claims": objects(args, "claims", 16),
    }
    payload = encode(resolution)
    old = db.execute("SELECT * FROM decisions WHERE book=? AND id=?", (book, key)).fetchone()
    if old:
        if old["principal"] != principal_id or old["payload"] != payload:
            raise Rejected("Decision ID already identifies another input")
        return decision_view(old)
    actionable_change(db, book, owner, proposal_id)
    for claim in resolution["claims"]:
        if claim.get("layer") not in ("assertion", "interpretation"):
            raise Rejected("Curator edits concern assertions and interpretations; evidence comes from the sourced delta")
        for link in objects(claim, "links", 8):
            if not access(db, principal, identifier(link, "kb")):
                raise Rejected("Linked knowledge base unavailable")

    if assignment["policy"] == "review":
        # Validate the exact proposed publication, including revisions, graph
        # references and evidence invariants, in the same admission transaction.
        db.execute("SAVEPOINT validate_publication")
        try:
            publish(db, resolution, decision_id=key)
        finally:
            db.execute("ROLLBACK TO validate_publication")
            db.execute("RELEASE validate_publication")
        status, disposition = "awaiting_review", None
    else:
        status, disposition = "published", encode(publish(db, resolution, decision_id=key))
    db.execute("INSERT INTO decisions VALUES(?,?,?,?,?,?,?,?)",
               (book, key, principal_id, payload, owner, proposal_id, status, disposition))
    return decision_view(db.execute("SELECT * FROM decisions WHERE book=? AND id=?", (book, key)).fetchone())


def reviews(db, book, args):
    offset = number(args, "offset", 0)
    rows = db.execute(
        "SELECT * FROM decisions WHERE book=? ORDER BY rowid DESC LIMIT 17 OFFSET ?", (book, offset),
    ).fetchall()
    return {"reviews": [{**decision_view(row), "curator": json.loads(row["principal"]),
                          "proposal": json.loads(row["payload"])} for row in rows[:16]],
            "next_offset": offset + 16 if len(rows) > 16 else None}


def review(db, book, args):
    key = identifier(args, "decision_id")
    row = db.execute("SELECT * FROM decisions WHERE book=? AND id=?", (book, key)).fetchone()
    if row is None:
        raise Rejected("Decision unavailable")
    if args["action"] == "approve":
        if row["status"] == "published":
            return decision_view(row)
        if row["status"] != "awaiting_review":
            raise Rejected("Decision is not awaiting operator review")
        disposition = publish(db, json.loads(row["payload"]), decision_id=key)
        db.execute("UPDATE decisions SET status='published',disposition=? WHERE book=? AND id=?",
                   (encode(disposition), book, key))
    else:
        reason = field(args, "reason", 1000)
        if row["status"] == "returned" and json.loads(row["disposition"])["reason"] == reason:
            return decision_view(row)
        if row["status"] != "awaiting_review":
            raise Rejected("Decision is not awaiting operator review")
        db.execute("UPDATE decisions SET status='returned',disposition=? WHERE book=? AND id=?",
                   (encode({"reason": reason}), book, key))
        assignment = db.execute("SELECT * FROM curators WHERE book=?", (book,)).fetchone()
        if assignment:
            queue_wake(db, assignment, row["submitter"], row["proposal_id"], "returned:" + key)
    return decision_view(db.execute("SELECT * FROM decisions WHERE book=? AND id=?", (book, key)).fetchone())


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *_args, **_kwargs):
        return None


def dispatch_wakes(path, port, data_dir):
    transport = urllib.request.build_opener(urllib.request.ProxyHandler({}), NoRedirect())
    base = f"http://127.0.0.1:{port}"
    while True:
        try:
            now = int(time.time())
            wakes = transact(path, lambda db: db.execute(
                """SELECT w.*,k.owner,k.machine,k.resident FROM wakes w
                   JOIN curators k ON k.book=w.book AND k.binding=w.binding
                   JOIN changes c ON c.book=w.book AND c.owner=w.submitter AND c.id=w.proposal_id
                   WHERE w.accepted=0 AND w.next_attempt<=? AND c.disposition IS NULL
                   AND NOT EXISTS(SELECT 1 FROM decisions d WHERE d.book=w.book AND d.submitter=w.submitter
                                  AND d.proposal_id=w.proposal_id AND d.status='awaiting_review')
                   ORDER BY w.next_attempt,w.rowid LIMIT 4""", (now,),
            ).fetchall())
            if wakes:
                try:
                    with (data_dir / "control-token").open() as secret:
                        token = secret.read(129).strip()
                    headers = {"Authorization": "Bearer " + token, "Content-Type": "application/json"}
                    with transport.open(urllib.request.Request(base + "/api/status", headers=headers), timeout=4) as response:
                        local = machine_key(json.loads(response.read(LIMIT)), "identity")
                except (ValueError, OSError, KeyError):
                    time.sleep(2)
                    continue
                for row in wakes:
                    args = {"kb": row["book"], **{name: row[name] for name in ("id", "owner", "machine", "resident")}}
                    packet = {"peer": local, "request": {"op": "knowledge_wake", "args": args}}
                    accepted = False
                    last_error = None
                    try:
                        request = urllib.request.Request(base + "/api/operation", data=encode(packet).encode(), headers=headers)
                        with transport.open(request, timeout=4) as response:
                            receipt = json.loads(response.read(LIMIT))
                        accepted = receipt.get("id") == row["id"]
                        if not accepted:
                            last_error = "Unexpected mailbox receipt"
                    except urllib.error.HTTPError as exc:
                        last_error = f"Local Boxen rejected wake ({exc.code})"
                    except (ValueError, OSError):
                        last_error = "Local Boxen wake request unavailable"
                    delay = min(60, 2 ** min(6, row["attempt"] + 1))
                    transact(path, lambda db: db.execute(
                        "UPDATE wakes SET accepted=?,attempt=attempt+1,next_attempt=?,last_error=? WHERE id=? AND accepted=0",
                        (accepted, int(time.time()) + delay, last_error, row["id"]),
                    ), write=True)
        except sqlite3.Error:
            pass
        time.sleep(2)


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
    if action == "assign":
        return assign(db, book, args)
    if action == "unassign":
        db.execute("DELETE FROM curators WHERE book=?", (book,))
        return {"kb": book, "assigned": False}
    if action == "curator":
        row = db.execute("SELECT * FROM curators WHERE book=?", (book,)).fetchone()
        return {"curator": dict(row) if row else None}
    if action == "dependents":
        return dependents(db, book, args)
    if action == "reviews":
        return reviews(db, book, args)
    if action in ("approve", "return_review"):
        return review(db, book, args)
    if action == "rewake":
        assignment = db.execute("SELECT * FROM curators WHERE book=?", (book,)).fetchone()
        if assignment is None:
            raise Rejected("No curator is assigned")
        row = actionable_change(db, book, identifier(args, "owner"), identifier(args, "proposal_id"))
        wake_id = identifier(args, "wake_id")
        queue_wake(db, assignment, row["owner"], row["id"], wake_id)
        return {"queued": True, "wake_id": wake_id}
    if action == "revision":
        revision = number(args, "revision", minimum=1)
        row = db.execute("SELECT decision FROM revisions WHERE book=? AND revision=?", (book, revision)).fetchone()
        if row is None:
            raise Rejected("Publication revision unavailable")
        return json.loads(row["decision"])
    if action == "pending":
        return pending(db, book, args)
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


def serve(path, port, token, control):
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
                principal = Principal(machine_key(request, "owner"), machine_key(request, "machine"),
                                      machine_key(request, "actor"), machine_key(request, "host"),
                                      request.get("resident") is True)
                args = request.get("args")
                if not isinstance(args, dict):
                    raise Rejected("Tool arguments require an object")
                result = transact(path, lambda db: agent_operation(db, principal, args),
                                  write=args.get("action") in ("propose", "decide"))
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
        if control is not None:
            threading.Thread(target=dispatch_wakes, args=(path, *control), daemon=True).start()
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
    server.add_argument("--boxen-ui-port", type=int)
    server.add_argument("--boxen-data-dir", type=Path)
    args = parser.parse_args()
    try:
        # All entry points can open a database created by the preceding slice.
        with connection(args.db) as db:
            if args.command == "init":
                db.execute("PRAGMA journal_mode=WAL")
            db.executescript(SCHEMA)
        if args.command == "operator":
            request = decode(sys.stdin.buffer.read(LIMIT + 1))
            reads = ("pending", "revision", "dependents", "curator", "reviews")
            print(encode(transact(args.db, lambda db: operator_operation(db, request),
                                  write=request.get("action") not in reads)))
        elif args.command == "serve":
            with open(args.token_file, "rb") as secret:
                token = secret.read(129).strip()
            if not re.fullmatch(rb"[a-fA-F0-9]{64}", token):
                raise Rejected("Token file requires a 64-digit random hex token")
            control = None
            if args.boxen_data_dir is not None or args.boxen_ui_port is not None:
                if args.boxen_data_dir is None or not 0 < (args.boxen_ui_port or 0) < 65536:
                    raise Rejected("Boxen wake delivery requires both the data directory and UI port")
                control = (args.boxen_ui_port, args.boxen_data_dir)
            serve(args.db, args.port, token, control)
    except (ValueError, OSError, sqlite3.Error) as exc:
        parser.exit(1, f"{exc}\n")


if __name__ == "__main__":
    main()
