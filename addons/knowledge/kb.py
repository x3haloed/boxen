"""Optional Boxen knowledge service. SQLite owns publication and proposal state."""

import argparse
from collections import Counter, defaultdict
from contextlib import contextmanager
from dataclasses import dataclass
import hashlib
import hmac
import itertools
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import math
import os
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
ACTIVE_STATUSES = frozenset({"current", "contested", "under_review"})
HISTORICAL_STATUSES = frozenset({"invalidated", "rejected"})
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
CREATE TABLE IF NOT EXISTS claim_embeddings (
    book TEXT NOT NULL, id TEXT NOT NULL, embedding_hash TEXT NOT NULL,
    embedding_model TEXT NOT NULL, embedding_json TEXT NOT NULL,
    PRIMARY KEY(book, id)
);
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


# ---------------------------------------------------------------------------
# Code + Prose Tokenization, Character 4-Grams & IDF-Anchored Excerpts
# ---------------------------------------------------------------------------

_CAMEL_1 = re.compile(r"([a-z0-9])([A-Z])")
_CAMEL_2 = re.compile(r"([A-Z]+)([A-Z][a-z])")
_COMPOUND_RE = re.compile(r"[a-zA-Z0-9][a-zA-Z0-9_\-./:]*[a-zA-Z0-9]|[a-zA-Z0-9]+")
_SUB_SPLIT_RE = re.compile(r"[_\-./:]+")

EXTENDED_STOPWORDS = frozenset({
    "a", "about", "after", "also", "an", "and", "any", "are", "as", "at", "be",
    "because", "been", "before", "but", "by", "can", "could", "did", "discussed",
    "do", "does", "don", "dont", "even", "for", "from", "get", "got", "had", "has",
    "have", "here", "how", "i", "if", "in", "into", "is", "it", "its", "just",
    "like", "make", "may", "me", "might", "more", "most", "my", "need", "needs",
    "of", "oh", "on", "only", "or", "other", "our", "out", "over", "project",
    "really", "remind", "right", "same", "should", "so", "some", "something",
    "still", "such", "take", "talking", "than", "that", "the", "their", "them",
    "then", "there", "these", "they", "thing", "this", "those", "thread",
    "through", "to", "under", "until", "us", "use", "used", "using", "very",
    "want", "was", "way", "we", "well", "were", "what", "when", "where", "which",
    "while", "who", "will", "with", "work", "would", "yet", "you", "your",
})


def light_stem(word):
    w = word.lower()
    if len(w) <= 3 or any(ch.isdigit() for ch in w):
        return w
    for suf, rep in (
        ("ization", "ize"), ("ational", "ate"), ("fulness", "ful"), ("iveness", "ive"),
        ("ilities", "il"), ("ability", "abl"), ("ement", "e"), ("ation", "at"),
        ("ition", "it"), ("ments", "ment"), ("ingly", ""), ("edly", ""),
        ("ting", "t"), ("ning", "n"), ("ring", "r"), ("ing", ""),
        ("ies", "y"), ("ied", "y"), ("ers", "er"), ("ed", ""), ("es", ""),
        ("ly", ""), ("s", ""),
    ):
        if w.endswith(suf) and len(w) - len(suf) >= 3:
            return w[: -len(suf)] + rep
    return w


def _is_code_or_id_token(raw):
    return (
        any(ch.isdigit() for ch in raw)
        or any(ch in raw for ch in "_-./:")
        or (any(c.isupper() for c in raw[1:]) and any(c.islower() for c in raw))
    )


def tokenize_query_weighted(text):
    if not text:
        return []
    weights = {}
    for m in _COMPOUND_RE.finditer(text):
        raw = m.group(0)
        low = raw.lower()
        if low in EXTENDED_STOPWORDS:
            continue
        is_code = _is_code_or_id_token(raw)
        has_delim = any(c in raw for c in "_-./:")
        has_camel = any(c.isupper() for c in raw[1:]) and any(c.islower() for c in raw)
        if has_delim or has_camel:
            weights[low] = max(weights.get(low, 0.0), 1.45)
            camel_split = _CAMEL_2.sub(r"\1 \2", _CAMEL_1.sub(r"\1 \2", raw))
            for sub in _SUB_SPLIT_RE.split(camel_split.replace(" ", "_")):
                sl = sub.lower()
                if len(sl) < 2 or sl in EXTENDED_STOPWORDS:
                    continue
                st = light_stem(sl)
                weights[st] = max(weights.get(st, 0.0), 0.75)
        else:
            st = light_stem(low)
            weights[st] = max(weights.get(st, 0.0), 1.35 if is_code else 1.0)
    if not weights:
        for m in _COMPOUND_RE.finditer(text):
            w = light_stem(m.group(0).lower())
            weights[w] = 1.0
    return list(weights.items())


def tokenize_doc_lean(text):
    if not text:
        return []
    out = []
    for m in _COMPOUND_RE.finditer(text):
        raw = m.group(0)
        low = raw.lower()
        if low in EXTENDED_STOPWORDS:
            continue
        has_delim = any(c in raw for c in "_-./:")
        has_camel = any(c.isupper() for c in raw[1:]) and any(c.islower() for c in raw)
        if has_delim or has_camel:
            out.append(low)
            camel_split = _CAMEL_2.sub(r"\1 \2", _CAMEL_1.sub(r"\1 \2", raw))
            for sub in _SUB_SPLIT_RE.split(camel_split.replace(" ", "_")):
                sl = sub.lower()
                if len(sl) < 2 or sl in EXTENDED_STOPWORDS:
                    continue
                out.append(light_stem(sl))
        else:
            out.append(light_stem(low))
    return out


def char_4grams(text):
    grams = []
    for w in re.findall(r"[a-zA-Z0-9]+", text):
        low = w.lower()
        if len(low) < 3 or low in EXTENDED_STOPWORDS:
            continue
        padded = f"<{low}>"
        for i in range(len(padded) - 3):
            grams.append(padded[i : i + 4])
    return grams


def anchor_excerpt_idf(text, query_terms, idf, *, max_chars=640):
    s = (text or "").strip()
    if len(s) <= max_chars:
        return s
    low = s.lower()
    raw_terms = [t.lower() for t in query_terms if len(t) >= 2]
    positions = []
    for t in raw_terms:
        w = idf.get(t, idf.get(light_stem(t), 1.5))
        start = 0
        hits = 0
        while hits < 4:
            pos = low.find(t, start)
            if pos == -1:
                break
            positions.append((pos, w))
            start = pos + len(t)
            hits += 1
    if not positions:
        half = max_chars // 2 - 4
        return s[:half].rstrip() + " … " + s[-half:].lstrip()

    positions.sort(key=lambda x: x[0])
    best_score = -1.0
    best_center = positions[0][0]
    for pos, _ in positions:
        w_start = max(0, pos - max_chars // 3)
        w_end = w_start + max_chars
        sc = sum(wt for p2, wt in positions if w_start <= p2 <= w_end)
        if sc > best_score:
            best_score = sc
            best_center = pos

    start = max(0, best_center - max_chars // 3)
    if start > 0:
        ws = s.find(" ", start, min(len(s), start + 48))
        if ws != -1:
            start = ws + 1
    end = min(len(s), start + max_chars)
    prefix = "…" if start > 0 else ""
    suffix = "…" if end < len(s) else ""
    return f"{prefix}{s[start:end].strip()}{suffix}"


# ---------------------------------------------------------------------------
# Optional Pluggable Embeddings (Disabled by Default; Zero Required Deps)
# ---------------------------------------------------------------------------


def embed_projection(doc):
    parts = [f"Scope: {doc.get('scope', '')}", f"Title: {doc.get('title', '')}"]
    guards = "; ".join(
        g.get("condition", "")
        for g in doc.get("guards", [])
        if g.get("state", "active") != "retired" and g.get("condition")
    )
    if guards:
        parts.append(f"Guards: {guards}")
    body = (doc.get("body") or "").strip()
    body_proj = (body[:320] + " ... " + body[-580:]) if len(body) > 900 else body
    parts.append(body_proj)
    return "\n".join(parts)


def embedding_content_hash(doc, model_key):
    payload = f"{model_key}\x00{embed_projection(doc)}".encode("utf-8")
    return hashlib.sha256(payload).hexdigest()[:24]


def normalize_vector(vec):
    norm = math.sqrt(sum(float(v) * float(v) for v in vec))
    if norm <= 0.0:
        return [0.0 for _ in vec]
    return [float(v) / norm for v in vec]


def dot_product(a, b):
    if len(a) != len(b):
        return 0.0
    return sum(x * y for x, y in zip(a, b))


@dataclass(frozen=True)
class EmbedConfig:
    provider: str = "none"
    model: str = ""
    api_url: str = ""
    api_key: str = ""
    dimensions: int = 0
    cosine_floor: float = 0.42


class FastEmbedder:
    def __init__(self, model_name="BAAI/bge-small-en-v1.5", dimensions=384):
        self.model_name = model_name or "BAAI/bge-small-en-v1.5"
        self.dimensions = dimensions
        self.model_key = f"fastembed:{self.model_name}:{self.dimensions}"
        self._lock = threading.Lock()
        self._model = None

    def _get_model(self):
        if self._model is None:
            with self._lock:
                if self._model is None:
                    from fastembed import TextEmbedding

                    self._model = TextEmbedding(model_name=self.model_name)
        return self._model

    def embed_documents(self, texts):
        if not texts:
            return []
        model = self._get_model()
        return [normalize_vector([float(x) for x in vec]) for vec in model.embed(texts)]

    def embed_query(self, query):
        model = self._get_model()
        vec = next(model.query_embed(query))
        return normalize_vector([float(x) for x in vec])


class OpenAICompatEmbedder:
    def __init__(self, *, api_url, api_key, model_name, dimensions, timeout_s=10.0):
        self.api_url = api_url or "https://api.openai.com/v1/embeddings"
        self.api_key = api_key
        self.model_name = model_name or "text-embedding-3-small"
        self.dimensions = dimensions
        self.timeout_s = timeout_s
        self.model_key = f"openai_compat:{self.model_name}:{self.dimensions}"

    def _request(self, inputs):
        payload = {"model": self.model_name, "input": inputs}
        if self.dimensions and ("text-embedding-3" in self.model_name or "gemini" in self.model_name):
            payload["dimensions"] = self.dimensions
        headers = {"Content-Type": "application/json"}
        if self.api_key:
            headers["Authorization"] = f"Bearer {self.api_key}"
        req = urllib.request.Request(
            self.api_url, data=json.dumps(payload).encode("utf-8"), headers=headers, method="POST"
        )
        with urllib.request.urlopen(req, timeout=self.timeout_s) as resp:
            body = json.loads(resp.read().decode("utf-8"))
        rows = sorted(body["data"], key=lambda item: item.get("index", 0))
        return [normalize_vector([float(x) for x in r["embedding"]]) for r in rows]

    def embed_documents(self, texts):
        if not texts:
            return []
        out = []
        for i in range(0, len(texts), 32):
            out.extend(self._request(texts[i : i + 32]))
        return out

    def embed_query(self, query):
        return self._request([query])[0]


class GeminiEmbedder:
    def __init__(self, *, api_key, model_name="gemini-embedding-001", dimensions=768, timeout_s=10.0):
        self.api_key = api_key
        self.model_name = model_name or "gemini-embedding-001"
        self.dimensions = dimensions
        self.timeout_s = timeout_s
        self.model_key = f"gemini:{self.model_name}:{self.dimensions}"

    def _embed_one(self, text, task_type):
        url = (
            f"https://generativelanguage.googleapis.com/v1beta/models/"
            f"{self.model_name}:embedContent?key={self.api_key}"
        )
        payload = {
            "model": f"models/{self.model_name}",
            "content": {"parts": [{"text": text}]},
            "taskType": task_type,
        }
        if self.dimensions:
            payload["outputDimensionality"] = self.dimensions
        req = urllib.request.Request(
            url, data=json.dumps(payload).encode("utf-8"),
            headers={"Content-Type": "application/json"}, method="POST",
        )
        with urllib.request.urlopen(req, timeout=self.timeout_s) as resp:
            body = json.loads(resp.read().decode("utf-8"))
        return normalize_vector([float(x) for x in body["embedding"]["values"]])

    def embed_documents(self, texts):
        return [self._embed_one(t, "RETRIEVAL_DOCUMENT") for t in texts]

    def embed_query(self, query):
        return self._embed_one(query, "RETRIEVAL_QUERY")


def build_embedder(config):
    provider = (config.provider or "none").strip().lower()
    if provider in ("", "none"):
        return None
    if provider == "fastembed":
        return FastEmbedder(model_name=config.model or "BAAI/bge-small-en-v1.5",
                            dimensions=config.dimensions or 384)
    if provider == "openai_compat":
        return OpenAICompatEmbedder(
            api_url=config.api_url or "https://api.openai.com/v1/embeddings",
            api_key=config.api_key,
            model_name=config.model or "text-embedding-3-small",
            dimensions=config.dimensions,
        )
    if provider == "gemini":
        if not config.api_key:
            sys.stderr.write("BOXEN_KB_EMBED_PROVIDER=gemini requires an API key; using lexical mode\n")
            return None
        return GeminiEmbedder(
            api_key=config.api_key,
            model_name=config.model or "gemini-embedding-001",
            dimensions=config.dimensions or 768,
        )
    raise Rejected(f"Unsupported embed provider: {provider}")


# ---------------------------------------------------------------------------
# Revision-Keyed Disposable In-Memory KB Index (F2c BM25F + Optional F3c Hybrid)
# ---------------------------------------------------------------------------


class KBRevisionIndex:
    """Immutable in-memory index for one KB at `(revision, embed_model, embed_sig)`."""

    def __init__(self, book, revision, claims, vectors, *, embed_model="", embed_sig=""):
        self.book = book
        self.revision = revision
        self.embed_model = embed_model
        self.embed_sig = embed_sig
        self.claims = {}
        self.vectors = vectors
        self.inv = defaultdict(dict)
        self.doc_len = {}
        self.total_len = 0.0
        self.char_inv = defaultdict(dict)
        self.char_norm = {}
        self.reverse_links = defaultdict(list)

        for doc in claims:
            cid = doc["claim_id"]
            self.claims[cid] = doc
            for link in doc.get("links", []):
                rel = link.get("relation", "")
                if rel in ("depends_on", "conflicts_with") and link.get("kb") == book:
                    target_id = link.get("claim_id", "")
                    if target_id:
                        self.reverse_links[target_id].append((rel, cid))

            t_title = Counter(tokenize_doc_lean(doc.get("title", "")))
            t_meta = Counter(tokenize_doc_lean(f"{doc.get('scope', '')} {cid}"))
            guard_str = " ".join(
                g.get("condition", "")
                for g in doc.get("guards", [])
                if g.get("state", "active") != "retired"
            )
            t_guard = Counter(tokenize_doc_lean(guard_str))
            t_body = Counter(tokenize_doc_lean(doc.get("body", "")))

            combined = defaultdict(float)
            for tok, cnt in t_title.items():
                combined[tok] += 3.2 * min(cnt, 3)
            for tok, cnt in t_meta.items():
                combined[tok] += 2.6 * min(cnt, 3)
            for tok, cnt in t_guard.items():
                combined[tok] += 1.8 * min(cnt, 3)
            for tok, cnt in t_body.items():
                combined[tok] += float(cnt)

            eff_len = max(
                1.0,
                float(sum(t_title.values()) + sum(t_meta.values()) + sum(t_guard.values()) + sum(t_body.values())),
            )
            self.doc_len[cid] = eff_len
            self.total_len += eff_len
            for tok, wtf in combined.items():
                self.inv[tok][cid] = wtf

            body = doc.get("body", "")
            snippet = f"{doc.get('title', '')} {doc.get('scope', '')} {body[:240]} {body[-240:] if len(body) > 480 else ''}"
            for g, cnt in Counter(char_4grams(snippet)).items():
                self.char_inv[g][cid] = 1.0 + math.log(cnt)

        if self.claims:
            n_docs = len(self.claims)
            sq = defaultdict(float)
            for g, postings in self.char_inv.items():
                df = len(postings)
                if df > 0.30 * n_docs:
                    continue
                idf = math.log((n_docs + 1.0) / (df + 1.0)) + 1.0
                for cid, tfw in postings.items():
                    sq[cid] += (tfw * idf) ** 2
            for cid, s in sq.items():
                self.char_norm[cid] = math.sqrt(s) or 1.0

    @staticmethod
    def scope_matches(doc, scope, scope_prefix):
        c_scope = (doc.get("scope") or "").strip()
        if scope and c_scope != scope:
            return False
        if scope_prefix and not (c_scope == scope_prefix or c_scope.startswith(scope_prefix + ".")):
            return False
        return True

    @staticmethod
    def epistemic_tier(doc):
        status = doc.get("status", "current")
        layer = doc.get("layer", "assertion")
        if layer != "evidence" and status in ACTIVE_STATUSES:
            return 0
        if layer == "evidence" and status in ACTIVE_STATUSES:
            return 1
        return 2

    def score_lexical(self, query, *, scope="", scope_prefix="", include_historical=False,
                      use_char4=True, top_k=40):
        n_docs = len(self.claims)
        if n_docs == 0:
            return {}, {}
        q_pairs = tokenize_query_weighted(query)
        if not q_pairs:
            return {}, {}

        avg_len = max(12.0, self.total_len / n_docs)
        max_idf = math.log((n_docs + 0.5) / 1.5 + 1.0)
        tok_idf = {}
        total_q_idf = 0.0
        for tok, qw in q_pairs:
            df = len(self.inv.get(tok, ()))
            idf = math.log((n_docs - df + 0.5) / (df + 0.5) + 1.0) if df > 0 else max_idf
            tok_idf[tok] = idf
            total_q_idf += qw * idf
        total_q_idf = max(1e-6, total_q_idf)

        k1, b = 1.2, 0.45
        raw_bm25 = defaultdict(float)
        matched_idf = defaultdict(float)
        for tok, qw in q_pairs:
            postings = self.inv.get(tok)
            if not postings:
                continue
            idf = tok_idf[tok]
            for cid, wtf in postings.items():
                dl = self.doc_len[cid]
                denom = wtf + k1 * (1.0 - b + b * (dl / avg_len))
                raw_bm25[cid] += qw * idf * ((wtf * (k1 + 1.0)) / denom)
                matched_idf[cid] += qw * idf

        char_map = {}
        if use_char4:
            q_cnt = Counter(char_4grams(query))
            q_vec = {}
            for g, cnt in q_cnt.items():
                post = self.char_inv.get(g)
                if not post or len(post) > 0.30 * n_docs:
                    continue
                idf_g = math.log((n_docs + 1.0) / (len(post) + 1.0)) + 1.0
                q_vec[g] = (1.0 + math.log(cnt)) * idf_g
            q_norm = math.sqrt(sum(v * v for v in q_vec.values())) or 1.0
            dots = defaultdict(float)
            for g, qv in q_vec.items():
                post = self.char_inv[g]
                idf_g = math.log((n_docs + 1.0) / (len(post) + 1.0)) + 1.0
                for cid, tfw in post.items():
                    dots[cid] += qv * (tfw * idf_g)
            for cid, dot in dots.items():
                cos = dot / (q_norm * self.char_norm.get(cid, 1.0))
                if cos > 0.04:
                    char_map[cid] = cos

        cand_ids = set(raw_bm25.keys()) | set(char_map.keys())
        prelim = []
        for cid in cand_ids:
            doc = self.claims[cid]
            if not self.scope_matches(doc, scope, scope_prefix):
                continue
            if not include_historical and doc.get("status", "current") in HISTORICAL_STATUSES:
                continue
            bm25_norm = raw_bm25.get(cid, 0.0) / (total_q_idf * (k1 + 1.0))
            idf_cov = matched_idf.get(cid, 0.0) / total_q_idf
            cov_gate = 0.65 + 0.35 * idf_cov
            sc = (0.55 * bm25_norm + 0.45 * idf_cov) * cov_gate
            if use_char4 and cid in char_map:
                sc = 0.82 * sc + 0.28 * char_map[cid]
            prelim.append((sc, cid))

        prelim.sort(key=lambda x: (-x[0], x[1]))
        phrase_low = query.strip().lower()
        q_bigrams = [f"{q_pairs[i][0]} {q_pairs[i + 1][0]}" for i in range(len(q_pairs) - 1)]

        out = {}
        for sc, cid in prelim[: max(top_k, 40)]:
            doc = self.claims[cid]
            tb_low = f"{doc.get('title', '')} {doc.get('body', '')}".lower()
            if len(phrase_low) >= 6 and phrase_low in tb_low:
                sc += 0.14
            elif q_bigrams:
                bi_hits = sum(1 for bg in q_bigrams if bg in tb_low)
                if bi_hits > 0:
                    sc += 0.08 * min(1.0, bi_hits / max(1, len(q_bigrams)))
            out[cid] = sc
        return out, tok_idf


class KBIndexCache:
    def __init__(self, *, max_entries=32):
        self._lock = threading.RLock()
        self._entries = {}
        self._max_entries = max_entries

    def get_or_build(self, db, book, *, db_key="", embed_model=""):
        rev_row = db.execute("SELECT revision FROM books WHERE id=?", (book,)).fetchone()
        rev = int(rev_row["revision"]) if rev_row else 0
        embed_sig = ""
        if embed_model:
            sig_row = db.execute(
                "SELECT count(*) AS cnt, coalesce(group_concat(embedding_hash), '') AS sig FROM claim_embeddings WHERE book=? AND embedding_model=?",
                (book, embed_model),
            ).fetchone()
            embed_sig = f"{sig_row['cnt']}:{hashlib.sha256(sig_row['sig'].encode()).hexdigest()[:12]}"
        cache_key = (db_key, book)
        with self._lock:
            existing = self._entries.get(cache_key)
            if (existing is not None and existing.revision == rev
                    and existing.embed_model == embed_model and existing.embed_sig == embed_sig):
                return existing

        rows = db.execute(
            """SELECT c.document FROM claims c WHERE c.book=?
               AND c.revision=(SELECT max(revision) FROM claims WHERE book=c.book AND id=c.id)""",
            (book,),
        ).fetchall()
        claims = [json.loads(r["document"]) for r in rows]
        vectors = {}
        if embed_model:
            vrows = db.execute(
                "SELECT id, embedding_json FROM claim_embeddings WHERE book=? AND embedding_model=?",
                (book, embed_model),
            ).fetchall()
            for vr in vrows:
                try:
                    vec = json.loads(vr["embedding_json"])
                    if isinstance(vec, list) and vec:
                        vectors[vr["id"]] = [float(x) for x in vec]
                except (ValueError, TypeError):
                    pass

        idx = KBRevisionIndex(book, rev, claims, vectors, embed_model=embed_model, embed_sig=embed_sig)
        with self._lock:
            if len(self._entries) >= self._max_entries and cache_key not in self._entries:
                self._entries.pop(next(iter(self._entries)), None)
            self._entries[cache_key] = idx
        return idx


INDEX_CACHE = KBIndexCache()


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


def agent_operation(db, principal, args, *, db_key="", embedder=None, embed_cosine_floor=0.42):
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
        return search(db, principal, args, db_key=db_key, embedder=embedder,
                      embed_cosine_floor=embed_cosine_floor)

    if action == "scopes":
        return list_scopes(db, principal, args, db_key=db_key)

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
            return frontier(db, principal, book, args, db_key=db_key, embedder=embedder,
                            embed_cosine_floor=embed_cosine_floor)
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


def list_scopes(db, principal, args, *, db_key=""):
    book = identifier(args, "kb")
    if not access(db, principal, book):
        raise Rejected("Knowledge base unavailable")
    scope_prefix = field(args, "scope_prefix", 240, optional=True).strip()
    offset = number(args, "offset", 0, maximum=1_000_000)
    limit = min(100, number(args, "limit", 50, minimum=1))
    idx = INDEX_CACHE.get_or_build(db, book, db_key=db_key)

    buckets = {}
    all_scopes = set()
    for doc in idx.claims.values():
        sc = (doc.get("scope") or "").strip()
        if not sc:
            continue
        if scope_prefix and not (sc == scope_prefix or sc.startswith(scope_prefix + ".")):
            continue
        all_scopes.add(sc)
        entry = buckets.setdefault(sc, {"active_count": 0, "historical_count": 0, "active_titles": [], "hist_titles": []})
        if doc.get("status", "current") in ACTIVE_STATUSES:
            entry["active_count"] += 1
            if doc.get("layer") != "evidence" and len(entry["active_titles"]) < 3:
                entry["active_titles"].append(doc.get("title", ""))
        else:
            entry["historical_count"] += 1
            if len(entry["hist_titles"]) < 3:
                entry["hist_titles"].append(doc.get("title", ""))

    sorted_scopes = sorted(buckets.keys())
    page_rows = []
    for sc in sorted_scopes[offset : offset + limit]:
        entry = buckets[sc]
        prefix_dot = sc + "."
        children = sorted(
            {other[len(prefix_dot):].split(".", 1)[0] for other in all_scopes if other.startswith(prefix_dot)}
        )[:12]
        titles = entry["active_titles"] or entry["hist_titles"]
        page_rows.append({
            "scope": sc,
            "active_count": entry["active_count"],
            "historical_count": entry["historical_count"],
            "subscopes": children,
            "sample_titles": titles,
        })
    while len(encode(page_rows).encode()) > LIMIT and page_rows:
        page_rows.pop()
    next_offset = offset + len(page_rows) if offset + len(page_rows) < len(sorted_scopes) else None
    return {
        "kb": book,
        "revision": idx.revision,
        "total_scopes": len(sorted_scopes),
        "scopes": page_rows,
        "next_offset": next_offset,
    }


def _expand_related_neighbors(db, principal, claim, index_map, *, max_neighbors=4):
    book = claim["kb"]
    cid = claim["claim_id"]
    neighbors = []
    seen = {(book, cid)}

    def add_neighbor(nb_kb, nb_id, relation, direction):
        if len(neighbors) >= max_neighbors or (nb_kb, nb_id) in seen:
            return
        if not access(db, principal, nb_kb):
            return
        nb_doc = None
        nb_idx = index_map.get(nb_kb)
        if nb_idx is not None:
            nb_doc = nb_idx.claims.get(nb_id)
        if nb_doc is None:
            nb_doc = latest(db, nb_kb, nb_id)
        if nb_doc is None:
            return
        seen.add((nb_kb, nb_id))
        neighbors.append({
            "kb": nb_kb,
            "claim_id": nb_id,
            "relation": relation,
            "direction": direction,
            "title": nb_doc.get("title", ""),
            "scope": nb_doc.get("scope", ""),
            "status": nb_doc.get("status", "current"),
            "layer": nb_doc.get("layer", "assertion"),
        })

    for ref in claim.get("links", []):
        rel = ref.get("relation", "")
        if rel in ("depends_on", "conflicts_with"):
            add_neighbor(ref["kb"], ref["claim_id"], rel, "outgoing")

    if len(neighbors) < max_neighbors:
        in_rows = db.execute(
            """SELECT book AS kb, id AS claim_id, relation FROM links
               WHERE target_book=? AND target_id=? AND relation IN ('depends_on','conflicts_with')
               ORDER BY book, id, relation LIMIT 16""",
            (book, cid),
        ).fetchall()
        for row in in_rows:
            add_neighbor(row["kb"], row["claim_id"], row["relation"], "incoming")
    return neighbors


def search(db, principal, args, *, db_key="", embedder=None, embed_cosine_floor=0.42):
    query = field(args, "query", 500).strip()
    q_pairs = tokenize_query_weighted(query)
    if not q_pairs:
        raise Rejected("Search requires at least one term")
    books = args.get("kbs")
    if books is None:
        books = [identifier(args, "kb")]
    if not isinstance(books, list) or not 1 <= len(books) <= 16:
        raise Rejected("Search accepts one to sixteen KB IDs")
    books = list(dict.fromkeys(identifier({"kb": book}, "kb") for book in books))
    rights_map = {}
    for book in books:
        r = access(db, principal, book)
        if not r:
            raise Rejected("Knowledge base unavailable")
        rights_map[book] = r

    scope = field(args, "scope", 240, optional=True).strip()
    scope_prefix = field(args, "scope_prefix", 240, optional=True).strip()
    limit = min(10, number(args, "limit", 6, minimum=1))
    if "include_historical" in args:
        if not isinstance(args["include_historical"], bool):
            raise Rejected("include_historical requires a boolean")
        include_historical = args["include_historical"]
    else:
        include_historical = all(rights_map[b]["curator"] is not None for b in books)
    if "expand_related" in args:
        if not isinstance(args["expand_related"], bool):
            raise Rejected("expand_related requires a boolean")
        expand_related = args["expand_related"]
    else:
        expand_related = True

    embed_model = embedder.model_key if embedder is not None else ""
    index_map = {
        book: INDEX_CACHE.get_or_build(db, book, db_key=db_key, embed_model=embed_model)
        for book in books
    }

    q_vec = None
    embed_failed = False
    any_vectors = bool(embedder is not None and any(idx.vectors for idx in index_map.values()))
    if any_vectors:
        try:
            q_vec = embedder.embed_query(query)
        except Exception as exc:
            sys.stderr.write(f"kb embed_query failed, falling back to lexical_char4: {exc}\n")
            q_vec = None
            embed_failed = True

    raw_scored = []
    tok_idf_by_book = {}
    used_hybrid = False
    for book in books:
        idx = index_map[book]
        hybrid_here = bool(q_vec is not None and idx.vectors)
        if hybrid_here:
            used_hybrid = True
        lex_scores, tok_idf = idx.score_lexical(
            query,
            scope=scope,
            scope_prefix=scope_prefix,
            include_historical=include_historical,
            use_char4=not hybrid_here,
            top_k=max(40, limit * 4),
        )
        tok_idf_by_book[book] = tok_idf

        sem_scores = {}
        if hybrid_here:
            denom = max(1e-6, 1.0 - embed_cosine_floor)
            for cid, vec in idx.vectors.items():
                doc = idx.claims.get(cid)
                if doc is None or not idx.scope_matches(doc, scope, scope_prefix):
                    continue
                if not include_historical and doc.get("status", "current") in HISTORICAL_STATUSES:
                    continue
                cos = dot_product(q_vec, vec)
                if cos > embed_cosine_floor:
                    sem_scores[cid] = max(0.0, (cos - embed_cosine_floor) / denom)

        cand_ids = set(lex_scores.keys()) | set(sem_scores.keys())
        for cid in cand_ids:
            doc = idx.claims[cid]
            lex_sc = lex_scores.get(cid, 0.0)
            sem_sc = sem_scores.get(cid, 0.0)
            if hybrid_here:
                sc = 0.62 * lex_sc + 0.58 * sem_sc
                if lex_sc > 0.0 and sem_sc > 0.0:
                    sc += 0.08 * min(lex_sc, sem_sc)
            else:
                sc = lex_sc
            tier = idx.epistemic_tier(doc)
            if tier == 1:
                sc *= 0.92 if include_historical else 0.85
            elif tier == 2:
                sc *= 0.55 if include_historical else 0.45
            sort_tier = 0 if include_historical else tier
            raw_scored.append((sort_tier, tier, sc, book, cid, doc))

    # Same-(kb, scope) active cap when include_historical=True so current truth outranks
    # its invalidated twin in the same scope while standalone historical warnings stay visible.
    if include_historical and raw_scored:
        active_best_by_scope = {}
        for _, tier, sc, book, _, doc in raw_scored:
            if tier == 0:
                key = (book, (doc.get("scope") or "").strip())
                if sc > active_best_by_scope.get(key, 0.0):
                    active_best_by_scope[key] = sc
        adjusted = []
        for sort_tier, tier, sc, book, cid, doc in raw_scored:
            if tier == 2:
                active_best = active_best_by_scope.get((book, (doc.get("scope") or "").strip()), 0.0)
                if active_best >= 0.15:
                    sc = min(sc, active_best * 0.92)
            adjusted.append((sort_tier, sc, book, cid, doc))
    else:
        adjusted = [(sort_tier, sc, book, cid, doc) for sort_tier, _, sc, book, cid, doc in raw_scored]

    adjusted.sort(key=lambda x: (x[0], -x[1], x[2], x[3]))
    raw_q_terms = list(dict.fromkeys(re.findall(r"[a-zA-Z0-9_\-./:]+", query)))
    q_tok_list = [t for t, _ in q_pairs]

    cards = []
    for pos, (_, sc, book, cid, claim) in enumerate(adjusted[:limit]):
        card = visible_claim(db, principal, claim)
        body = card.pop("body")
        card["body_excerpt"] = anchor_excerpt_idf(
            body, raw_q_terms + q_tok_list, tok_idf_by_book.get(book, {}), max_chars=640
        )
        card["score"] = round(sc, 4)
        if expand_related and pos < 5:
            related = _expand_related_neighbors(db, principal, claim, index_map)
            if related:
                card["related"] = related
        cards.append(card)
    while len(encode(cards).encode()) > LIMIT and cards:
        cards.pop()
    mode = "hybrid" if used_hybrid else ("lexical_char4_fallback" if embed_failed else "lexical_char4")
    return {
        "hits": cards,
        "more_matches": len(adjusted) > len(cards),
        "limit_applied": limit,
        "search_mode": mode,
    }


def frontier(db, principal, book, args, *, db_key="", embedder=None, embed_cosine_floor=0.42):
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

    waves = [
        search(
            db, principal,
            {"kb": book, "query": q, "limit": 6, "include_historical": True, "expand_related": False},
            db_key=db_key, embedder=embedder, embed_cosine_floor=embed_cosine_floor,
        )["hits"]
        for q in queries
    ]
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


def sync_claim_embeddings(path, book, embedder, *, claim_ids=None, force=False):
    """Post-commit, non-fatal embedding writer for optional hybrid KB search."""
    if embedder is None:
        return {"kb": book, "embedded": 0, "skipped": 0, "failed": 0, "model": None}
    try:
        def load_candidates(db):
            if claim_ids is not None:
                docs = [latest(db, book, cid) for cid in claim_ids]
                docs = [d for d in docs if d is not None]
            else:
                rows = db.execute(
                    """SELECT c.document FROM claims c WHERE c.book=?
                       AND c.revision=(SELECT max(revision) FROM claims WHERE book=c.book AND id=c.id)""",
                    (book,),
                ).fetchall()
                docs = [json.loads(r["document"]) for r in rows]
            existing = {
                row["id"]: (row["embedding_hash"], row["embedding_model"])
                for row in db.execute(
                    "SELECT id, embedding_hash, embedding_model FROM claim_embeddings WHERE book=?",
                    (book,),
                ).fetchall()
            }
            return docs, existing

        docs, existing = transact(path, load_candidates, write=False)
        to_embed = []
        skipped = 0
        for doc in docs:
            cid = doc["claim_id"]
            h = embedding_content_hash(doc, embedder.model_key)
            if not force and existing.get(cid) == (h, embedder.model_key):
                skipped += 1
                continue
            to_embed.append((cid, h, embed_projection(doc)))
        if not to_embed:
            return {"kb": book, "embedded": 0, "skipped": skipped, "failed": 0, "model": embedder.model_key}

        vectors = embedder.embed_documents([item[2] for item in to_embed])
        rows_to_write = [
            (book, cid, h, embedder.model_key, encode([round(v, 6) for v in vec]))
            for (cid, h, _), vec in zip(to_embed, vectors)
        ]

        def persist(db):
            db.executemany(
                "INSERT OR REPLACE INTO claim_embeddings(book,id,embedding_hash,embedding_model,embedding_json) VALUES(?,?,?,?,?)",
                rows_to_write,
            )

        transact(path, persist, write=True)
        return {"kb": book, "embedded": len(rows_to_write), "skipped": skipped, "failed": 0, "model": embedder.model_key}
    except Exception as exc:
        sys.stderr.write(f"kb sync_claim_embeddings failed for {book}: {exc}\n")
        return {"kb": book, "embedded": 0, "skipped": 0, "failed": 1, "model": embedder.model_key, "error": str(exc)}


def serve(path, port, token, control, *, embedder=None, embed_cosine_floor=0.42):
    db_key = str(Path(path).resolve())

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_args):
            pass

        def setup(self):
            super().setup()
            self.connection.settimeout(8)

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
                result = transact(
                    path,
                    lambda db: agent_operation(
                        db, principal, args, db_key=db_key,
                        embedder=embedder, embed_cosine_floor=embed_cosine_floor,
                    ),
                    write=args.get("action") in ("propose", "decide"),
                )
                if (embedder is not None and args.get("action") == "decide"
                        and isinstance(result, dict) and result.get("status") == "published"):
                    disp = result.get("disposition") or {}
                    cids = disp.get("claims") or []
                    if cids:
                        sync_claim_embeddings(path, result["kb"], embedder, claim_ids=cids)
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


def _add_embed_args(parser):
    parser.add_argument("--embed-provider", default=os.environ.get("BOXEN_KB_EMBED_PROVIDER", "none"))
    parser.add_argument("--embed-model", default=os.environ.get("BOXEN_KB_EMBED_MODEL", ""))
    parser.add_argument("--embed-api-url", default=os.environ.get("BOXEN_KB_EMBED_API_URL", ""))
    parser.add_argument("--embed-api-key", default=os.environ.get("BOXEN_KB_EMBED_API_KEY", ""))
    parser.add_argument("--embed-dimensions", type=int,
                        default=int(os.environ.get("BOXEN_KB_EMBED_DIMENSIONS", "0") or "0"))
    parser.add_argument("--embed-cosine-floor", type=float,
                        default=float(os.environ.get("BOXEN_KB_EMBED_COSINE_FLOOR", "0.42") or "0.42"))


def _embed_config_from_args(args):
    return EmbedConfig(
        provider=getattr(args, "embed_provider", "none"),
        model=getattr(args, "embed_model", ""),
        api_url=getattr(args, "embed_api_url", ""),
        api_key=getattr(args, "embed_api_key", ""),
        dimensions=getattr(args, "embed_dimensions", 0),
        cosine_floor=getattr(args, "embed_cosine_floor", 0.42),
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--db", required=True)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("init")
    op_cmd = commands.add_parser("operator", help="JSON operator request on stdin")
    _add_embed_args(op_cmd)
    reindex_cmd = commands.add_parser("reindex-embeddings", help="Backfill or refresh optional claim embeddings")
    reindex_cmd.add_argument("--kb", required=True)
    reindex_cmd.add_argument("--force", action="store_true")
    _add_embed_args(reindex_cmd)
    server = commands.add_parser("serve")
    server.add_argument("--port", required=True, type=int)
    server.add_argument("--token-file", required=True)
    server.add_argument("--boxen-ui-port", type=int)
    server.add_argument("--boxen-data-dir", type=Path)
    _add_embed_args(server)
    args = parser.parse_args()
    try:
        # All entry points can open a database created by the preceding slice.
        with connection(args.db) as db:
            if args.command == "init":
                db.execute("PRAGMA journal_mode=WAL")
            db.executescript(SCHEMA)
        if args.command == "operator":
            request = decode(sys.stdin.buffer.read(LIMIT + 1))
            cfg = _embed_config_from_args(args)
            embedder = build_embedder(cfg)
            if request.get("action") == "reindex_embeddings":
                book = identifier(request, "kb")
                exists = transact(args.db, lambda db: db.execute("SELECT 1 FROM books WHERE id=?", (book,)).fetchone())
                if exists is None:
                    raise Rejected("Knowledge base unavailable")
                print(encode(sync_claim_embeddings(args.db, book, embedder, force=bool(request.get("force")))))
            else:
                reads = ("pending", "revision", "dependents", "curator", "reviews")
                result = transact(args.db, lambda db: operator_operation(db, request),
                                  write=request.get("action") not in reads)
                if embedder is not None:
                    act = request.get("action")
                    if act in ("publish", "resolve") and isinstance(result, dict):
                        cids = result.get("claims") or []
                        if cids:
                            sync_claim_embeddings(args.db, identifier(request, "kb"), embedder, claim_ids=cids)
                    elif act == "approve" and isinstance(result, dict) and result.get("status") == "published":
                        cids = (result.get("disposition") or {}).get("claims") or []
                        if cids:
                            sync_claim_embeddings(args.db, result["kb"], embedder, claim_ids=cids)
                print(encode(result))
        elif args.command == "reindex-embeddings":
            cfg = _embed_config_from_args(args)
            embedder = build_embedder(cfg)
            book = identifier({"kb": args.kb}, "kb")
            exists = transact(args.db, lambda db: db.execute("SELECT 1 FROM books WHERE id=?", (book,)).fetchone())
            if exists is None:
                raise Rejected("Knowledge base unavailable")
            print(encode(sync_claim_embeddings(args.db, book, embedder, force=args.force)))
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
            cfg = _embed_config_from_args(args)
            embedder = build_embedder(cfg)
            serve(args.db, args.port, token, control, embedder=embedder, embed_cosine_floor=cfg.cosine_floor)
    except (ValueError, OSError, sqlite3.Error) as exc:
        parser.exit(1, f"{exc}\n")


if __name__ == "__main__":
    main()
