# Knowledge bases for Boxen

The optional knowledge service stores independent KBs in a host-local SQLite
database. It owns published revisions, immutable evidence, typed claims and
dependencies, and pending changes. A Boxen agent can discover and search the KBs
granted to its workload owner, read current or exact claim revisions, submit a
sourced change, and check the outcome. The model sees the same tool on managed runtimes and built-in inference. Each KB has one storage host. Paired peers can discover its address and use it through Boxen without local database files, addon processes, or addon credentials.

## Setup

The service requires Python 3 with its standard-library SQLite module (no FTS5 or external packages required in default lexical mode). Run it on each host that owns KB files. Boxen itself keeps its normal standalone
binary and has no Python dependency when the addon is disabled.

Create a private directory for the database and token. Restrict access to the
Boxen daemon and knowledge service accounts. The setup below uses example paths.

```sh
umask 077
mkdir -p ./knowledge-state
python3 addons/knowledge/kb.py --db ./knowledge-state/knowledge.sqlite init
python3 -c 'import secrets; print(secrets.token_hex(32))' > ./knowledge-state/token
python3 addons/knowledge/kb.py --db ./knowledge-state/knowledge.sqlite serve \
  --port 42871 --token-file ./knowledge-state/token
```

Place a private `knowledge-addon.json` next to the daemon's `runs` directory.
The JSON fields are `port` (the listener port) and `token` (the contents of the
token file without its newline). The daemon contacts only IPv4 loopback. Install
or replace the file atomically, and remove it to disable access. Each dispatch
rechecks the file. Tool discovery reflects the setting on the next discovery
request or newly assembled built-in run. A runtime that caches its MCP tool
list may need to reconnect before it discovers a newly enabled tool. A request
already dispatched to the service can finish after disablement.

The loopback token authenticates the KB host daemon. On remote calls, Boxen
authenticates the execution peer through Noise. The execution daemon supplies
the owner and canonical thread from the run record. Agents supply only tool
arguments. A workload running on its owner's machine uses that identity's grant.
If the KB is accessed from a third machine, both the owner and the execution
machine need the relevant grant. A workload executing on the KB host retains
the owner-scoped behavior. As with other Boxen trust relationships, an admitted machine is trusted
to assert its own execution context. Curator access is bound separately to one
specific execution machine, owner and resident. The grants govern the tool boundary.
Boxen Full access permits ordinary filesystem operations on resources available
to the execution account. For privacy from workloads, the database, operator
shell, service token and daemon configuration need OS-level isolation from
those workloads.

## Operator interface

`kb.py --db PATH operator` accepts one JSON object on stdin and returns JSON
on stdout. The operator has authority over the database. The HTTP endpoint
exposes only the agent operations.

| Action | Fields besides `action` and `kb` |
| --- | --- |
| `create` | `charter` describing the subject and scope |
| `grant` | `owner` from `boxen identity` and `access` of `read`, `propose`, or `none` |
| `publish` | `expected_revision`, `reason`, and `claims` |
| `pending` | Optional `offset` for a page of proposals, each with its original observed KB revision |
| `resolve` | `expected_revision`, `owner`, `proposal_id`, `reason`, `outcome` and, for `accepted`, `claims` |
| `revision` | Exact publication `revision`. Returns the reason, claims touched and any linked proposal disposition |
| `assign` | Execution `machine`, resident `owner`, `resident` ID and optional `policy` of `review` (default) or `delegate` |
| `curator` / `unassign` | Inspect or remove the current assignment |
| `reviews` | Optional `offset` for staged and historical curator decisions, including claim drafts and the original revision |
| `approve` | `decision_id` for a staged decision |
| `return_review` | `decision_id` and `reason`. Returns the delta to the curator with the review feedback |
| `rewake` | Pending proposal `owner`, `proposal_id` and a stable `wake_id` for this retry |
| `dependents` | Target `claim_id` and optional `offset`. Returns current incoming edges across KBs in this database |
| `reindex_embeddings` | Optional `force` boolean. Rebuilds the disposable `claim_embeddings` cache for the configured embedding provider (also available as `kb.py --db PATH reindex-embeddings --kb ID`) |

For example, a new KB begins at revision zero.

```json
{"action":"create","kb":"deployments","charter":"Deployment guidance for the production and staging environments."}
```

A seed publication can contain evidence, scoped conclusions, and derived
guidance together. References are validated inside the transaction.

```json
{
  "action": "publish",
  "kb": "deployments",
  "expected_revision": 0,
  "reason": "Record a baseline from the capacity measurement",
  "claims": [
    {"claim_id":"measurement","layer":"evidence","status":"current","scope":"production","title":"Capacity measurement","body":"The test reached seven workers.","source":"report:capacity-test"},
    {"claim_id":"worker-limit","layer":"assertion","status":"current","scope":"production","title":"Worker limit","body":"The supported limit is seven workers.","links":[{"relation":"evidence","kb":"deployments","claim_id":"measurement"}]}
  ]
}
```

Claim layers are `evidence`, `assertion`, and `interpretation`. Statuses are
`current`, `contested`, `under_review`, `rejected`, and `invalidated`.
An evidence claim records an observation and has an immutable body and
source. Corrections produce another record. Other claims retain immutable
prior revisions. A rejected claim can reopen under review before it can become
current. Guards use `kind` of `assumption` or `reopen_on_violation`, a
`condition`, and optional `state` of `active`, `violated`, or `retired`.
Links use `relation` of `citation`, `evidence`, `depends_on`, or
`conflicts_with`, with a `kb`, `claim_id`, and optional exact `revision`.
An exact link pins the referenced claim version. Incoming edge queries let an
operator find downstream claims when a new version arrives.

Each publication is atomic and requires the current expected revision.
`resolve` links accepted claim changes to the sourced delta evidence.
`no_change` retains that evidence and records a decision without revising
existing claims. The `delta-` claim ID prefix identifies retained proposal
evidence. `declined` retains the proposal and reason in the receipt
history. A proposal ID is scoped to the KB and owner. An exact retry from the
same canonical thread returns the existing disposition and original observed
revision. A submission that changes input under the same ID is rejected.

## Agent use

`boxen_knowledge` provides `hosts`, `list`, `scopes`, `search`, `read`, `propose`, and
`proposal`. A peer discovers the storage host through the existing Boxen
membership exchange. It can select a host by identity or advertised name.
Without a selection, a tool call uses the local addon or the only advertised
host. If several remote hosts are advertised, the agent selects one.

`scopes` returns a paged catalog of scopes in a KB with active/historical claim
counts, direct child `subscopes`, and `sample_titles`, optionally narrowed by
`scope_prefix`. `search` accepts one KB or an explicit set of KBs on that host,
an optional exact `scope` or dotted `scope_prefix`, optional `include_historical`,
and optional `expand_related` (default `true`). It returns at most ten cards.
Larger requests return the bounded result with `limit_applied`.

Search builds a disposable, revision-keyed in-memory index per KB using
code+prose tokenization, OOV-calibrated BM25F, and character 4-grams (`lexical_char4`)
by default—no FTS5 mirror is queried. Participant search excludes `invalidated`
and `rejected` claims by default and tiers active assertions/interpretations ahead
of evidence; `include_historical=true` (also the default for assigned curators and
`frontier`) surfaces historical records with soft active-first calibration and a
same-scope active cap. Returned cards carry identity, scope, status, guards,
visible links, `score`, an IDF-anchored `body_excerpt`, and up to four ACL-checked
1-hop `depends_on`/`conflicts_with` neighbors in `related` on the top five hits.
The verb `read` can address the current version or a specific historical
revision. Search never includes a KB outside the owner's grants. Structured
links and `related` neighbors in inaccessible KBs are omitted from agent results.

### Optional hybrid embeddings

By default the service runs in pure lexical+subword mode (`--embed-provider none`).
To enable calibrated hybrid dense+lexical retrieval, configure an embedding
provider on `serve`, `operator`, or `reindex-embeddings` via CLI flags or
environment variables:

- `--embed-provider` / `BOXEN_KB_EMBED_PROVIDER`: `none` (default), `openai_compat`, `gemini`, or `fastembed`
- `--embed-model` / `BOXEN_KB_EMBED_MODEL`: provider model name
- `--embed-api-url` / `BOXEN_KB_EMBED_API_URL`: endpoint URL for `openai_compat` (defaults to OpenAI embeddings URL; works with local Ollama/vLLM servers)
- `--embed-api-key` / `BOXEN_KB_EMBED_API_KEY`: API key when required by the provider
- `--embed-dimensions` / `BOXEN_KB_EMBED_DIMENSIONS`: optional output dimensionality
- `--embed-cosine-floor` / `BOXEN_KB_EMBED_COSINE_FLOOR`: cosine similarity noise floor (default `0.42`)

Vectors are stored in a disposable `claim_embeddings` cache table, updated
post-commit on publication (non-fatal if the provider is unreachable), and can be
backfilled anytime via `kb.py --db PATH reindex-embeddings --kb ID`. If a query
embedding call fails at search time, the service falls back transparently to
`lexical_char4_fallback`.

A proposal records a sourced delta with a stable ID. An optional
`evidence_text` retains a verbatim excerpt separately from the submitter's
summary. The proposal stays pending until a decision is recorded.

## Enable resident curation

1. Create or choose a resident through Boxen's existing resident API or
   `resident-create` command. The resident's configuration sets its runtime,
   model, working directory and identity. Its Boxen host is the execution
   machine. Mailbox auto-activation allows pending changes to wake it. The
   curator can run on a different peer from the storage host.
2. On the KB host, send an `assign` operation to the local addon operator
   interface. Example fields are
   `{"action":"assign","kb":"deployments","machine":"<execution-public-key>","owner":"<resident-owner-public-key>","resident":"<resident-id>","policy":"review"}`.
   The assignment grants the resident curated access to this KB. Additional
   KBs retain their own assignments and read grants. Existing pending changes
   become eligible to wake the new curator.
3. Run the KB addon with both `--boxen-data-dir BOXEN_STATE_DIR` and
   `--boxen-ui-port PORT` in addition to the existing `serve` options. This
   enables delivery into the local Boxen daemon's mailbox using its loopback
   control capability. The process needs read access to that daemon's
   `control-token`. Boxen's ordinary mailbox transport handles cross-peer
   delivery and busy residents. Wake messages carry the host and KB address.
   The proposal payload lives in the KB and is available through its grants.

The curated tool actions are `queue`, `dependents`, `frontier`, and `decide`. The queue
exposes the scoped delta, the revision observed at intake, the current KB
revision, and any returned review. A curator can use ordinary search and claim
reads to inspect the affected subject, compare scopes and revisions, and traverse
downstream links. `frontier` accepts up to six confirmed affected claim IDs
and up to four queries describing downstream consequences. It traverses
same-KB reverse dependency links up to four hops and interleaves results from
the downstream searches to surface guidance that has no indexed link.

A decision concerns one delta and supplies a stable decision
ID, submitter, proposal ID, the inspected expected revision, a reason, and the
outcome. Accepted decisions specify the edits to assertions and interpretations.
Each draft can include an explicit `impact` of `update`, `invalidate`,
`reopen`, or `flag_conflict`. If any draft includes an impact, every draft
needs one. Publication validates the action against the state transition
and retains it in the disposition. An update can place current guidance under
review. Reopening requires a previously rejected claim.
The authoritative evidence is retained from the sourced delta. A no-change
decision retains the evidence and leaves the existing claims in place. A
declined decision records its reason.

With **review** policy, the staged decision is durable and the submission
reports `awaiting_review`. Publication happens when an operator approves the
decision. Approval rechecks the revision. If another publication advanced
the KB meanwhile, the operator can return the decision and the curator can
reassess against the new revision. With **delegate** policy, the same validated
decision publishes in one transaction as soon as the curator submits it.
Exact decision retries return the earlier receipt.

Wake records survive addon restarts. Their acceptance means Boxen retained the
mailbox message, and its delivery has a separate receipt. A resident activation
that stops before resolving a delta leaves it in the queue. An operator can
rewake it with a stable retry ID. This avoids an unbounded model retry loop on a
delta a curator cannot resolve. Files stay on the storage host. If that host
is unreachable, remote requests are unavailable until it returns.

## Verification

`python3 scripts/knowledge-smoke.py PATH_TO_BOXEN` covers tool access through
controlled Codex, Claude Code, Antigravity and built-in runtime peers.
`python3 scripts/knowledge-curation-smoke.py PATH_TO_BOXEN` uses three paired
daemons, exercises a resident across the network, and verifies review,
stale-revision recovery, delegated no-change, and the separate reader's result.
The optional `--live-codex EXECUTABLE` runs the curation through an already
authenticated Codex model and may consume the configured account's usage.

## Local knowledge viewer

`viewer.py` serves a read-only wiki for KBs granted to the selected Boxen
owner. It indexes published topics, searches claims, and links articles to
sources, related claims, and exact cited revisions.

Use `--db` to include a local SQLite database opened read-only. Use
`--boxen-ui-port` and `--boxen-data-dir` to also discover KBs on paired Boxen
peers that advertise the addon. These flags can be used without `--db` on a
machine with no KB files. In peer mode `--owner` is the local daemon's identity.
Grant that identity read access on the storage host for each KB it should see.
The viewer uses the local daemon's control token on loopback and Boxen's
authenticated peer transport for catalog and article requests. The browser
receives only the viewer's separate session cookie. A KB stays on its storage
host, and a host-qualified link keeps identically named KBs distinct.

The viewer binds only to IPv4 loopback. Its own random token file is protected
by the operating account.

```sh
umask 077
python3 -c 'import secrets; print(secrets.token_hex(32))' > ./knowledge-state/viewer-token
python3 addons/knowledge/viewer.py --db ./knowledge-state/knowledge.sqlite \
  --owner "$(boxen identity)" --token-file ./knowledge-state/viewer-token \
  --boxen-ui-port 42425 --boxen-data-dir ~/.boxen
```

A local launcher opens `http://127.0.0.1:42872/open/TOKEN`, with the contents
of the viewer token file substituted for `TOKEN`. The viewer redirects to
the clean address after setting a browser session cookie. The token URL
grants read access to the selected owner's viewer.

Older peer addon services support search, sources and article reads. The
alphabetical index requires the updated `kb.py` on the storage host. The
viewer uses the existing daemon protocol for both versions. Run
`python3 scripts/knowledge-viewer-smoke.py PATH_TO_BOXEN` to exercise the
viewer with two paired daemons and a temporary KB.
