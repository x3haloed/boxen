# Knowledge bases for Boxen

The optional knowledge service stores independent KBs in a host-local SQLite
database. It owns published revisions, immutable evidence, typed claims and
dependencies, and pending changes. A Boxen agent can discover and search the KBs
granted to its workload owner, read current or exact claim revisions, submit a
sourced change, and check the outcome. The model sees the same tool on managed
runtimes and built-in inference.

## Setup

The service requires Python 3 with SQLite FTS5. Install or run it on each
execution host that will serve a KB. Boxen itself keeps its normal standalone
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

The loopback token authenticates the daemon. The daemon supplies the owner and
canonical thread from the run record. Agents supply only tool arguments. Grants
apply per KB to the Boxen owner identity, which is the submitting machine's
public identity on a normal workload. The grant governs the tool boundary.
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
| `dependents` | Target `claim_id` and optional `offset`. Returns current incoming edges across KBs in this database |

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

`boxen_knowledge` provides `list`, `search`, `read`, `propose`, and
`proposal`. Search accepts one KB or an explicit set of KBs and an optional
exact scope. The index searches the latest version of each claim and returns
bounded cards with identity, scope, status, guards, and visible links.
The verb `read` can address the current version or a specific historical
revision. Search never includes a KB outside the owner's grants. Structured
links into inaccessible KBs are omitted from agent results.

A proposal records a short, sourced delta with a stable ID. The proposal is
pending until the operator resolves it. This slice uses operator review and
publication. Curator assignment, wakeups, model-driven impact analysis, and
cross-host KB replication are future integrations. The search ranking is a
lexical baseline. The specialized curation and read-verification benchmark
results do not establish its retrieval quality.

The smoke test uses an isolated database, a running Boxen daemon and controlled
backend peers for Codex, Claude Code, Antigravity and built-in inference. Run
`python3 scripts/knowledge-smoke.py PATH_TO_BOXEN`.
