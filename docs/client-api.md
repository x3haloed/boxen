# Daemon clients (API version 2)

Boxen's daemon owns execution and retained history. The intended official client is a Rust desktop app; the embedded loopback web page is a temporary client. A custom GUI can implement the same workflow without the official GUI running. No client owns the lifetime of a workload, and no GUI-specific state is needed to discover or control accepted work.

Version 2 makes identity-bearing communication mailbox-based and rejects new direct resident starts. `/api/status.communication` reports `resident: "mailbox"` and `anonymous_thread: "request_response"`. Existing anonymous workload operations retain their behavior. This is an early evolving API, not a promised frozen compatibility layer. `GET /api/status` reports `api_version: 2`, the local machine `identity`, and paired `peers` (`key`, `label`). Requests use the local daemon's loopback origin, a normal matching Host header, and `Authorization: Bearer TOKEN`. The token comes from the daemon's printed control URL fragment or its private `BOXEN_HOME/control-token` file. Never send it to the executing peer, put it in query strings, or log it. It survives daemon restart; deleting the file while stopped revokes existing local clients. Browser clients additionally face the existing same-origin restrictions; native clients can use the loopback API directly.

## Requests

`POST /api/operation`, JSON content type:

```json
{
  "peer": "DESTINATION_PUBLIC_KEY",
  "address": "machine.lan:42424",
  "request": {"op": "list"}
}
```

Use the local `identity` and an empty address for local execution. Remote addresses route to an already paired, pinned identity over authenticated Noise. Local HTTP authentication identifies the local machine's client; the destination records that machine as the workload owner. Different clients on one requesting machine see the same workload catalog. Authenticated network members have full operator access to those runs while stored creation ownership remains unchanged. Identity-scoped runtime tools and connector runners retain their narrower contracts. See [network access and mail](network.md).

Operations:

| Request | Successful response |
| --- | --- |
| `{"op":"list"}` | Array of run snapshots in stable acceptance order |
| `{"op":"list","summary_page":{"after":null}}` | Up to 128 compact run summaries and a `next_after` cursor |
| `{"op":"get","id":"RUN_ID"}` | One network-operator-accessible run snapshot |
| `{"op":"start","spec":SPEC}` | Accepted or previously accepted snapshot |
| `{"op":"thread_import","spec":{"id":"BOXEN_ID","backend_thread_id":"CODEX_UUID"}}` | Read-only history snapshot with no model execution or resident attachment. Claude Code supplies `backend:"claude"` and the original absolute `cwd`. |
| `{"op":"resident_promote","spec":{"thread_id":"BOXEN_ID","name":"Name"}}` | Resident identity/mailbox attached to the existing conversation; no model execution |
| `{"op":"control","id":"RUN_ID","action":{"type":"steer","text":"..."}}` | `{"accepted":true}` |
| `{"op":"control","id":"RUN_ID","action":{"type":"cancel"}}` | `{"accepted":true}` |
| `{"op":"control","id":"RUN_ID","action":{"type":"respond","request_id":"BACKEND_REQUEST_ID","result":{}}}` | `{"accepted":true}` |
| `{"op":"tool_approvals","args":{"action":"get"}}` | Host-wide `computer_use` and `browser_use` booleans |
| `{"op":"tool_approvals","args":{"action":"set","computer_use":false}}` | Persisted settings; omitted booleans retain their values |

`start` is for identity-less threads; direct resident starts are rejected. Resident correspondence and independent activation use the [mailbox API](mailboxes.md). `SPEC` contains `id`, `thread_id`, `backend` (`codex`, `antigravity`, `openrouter`, or a configured [`chat-completions:NAME`](chat-completions.md)), `cwd` (an absolute destination-local directory, or omitted/empty for an automatic working area), `model` (omitted/empty for the configured default), and `prompt`. Generate a lowercase 64-character hex run ID before sending, and preserve it with the exact spec until acceptance is known. For a new conversation use that same ID as `thread_id`; follow-ups use the existing thread ID with a new run ID. Repeating the same ID, owner, and exact spec is idempotent. A different spec under that ID is rejected. Catalog discovery by ID can reconcile a response lost after acceptance. A response timeout is not a rejection and must not trigger a new run ID.

To change an anonymous conversation's working directory or model, send `start` with an `after` field alongside `spec`. Its value is the latest terminal run ID in that conversation. The daemon rejects a stale `after` before starting another run. An exact retry retains the original `after` and returns the already accepted run even after later turns. The accepted run records the change and describes it to the runtime. Codex attempts native session resume with the selected settings. The built-in runtime continues from retained conversation frames. The runtime kind remains fixed for a conversation.

Snapshots contain `record` (`spec`, `owner`, `created_at`), `status`, `backend_thread` (nullable), and `last_seq`. `created_at` is a millisecond acceptance timestamp advanced monotonically if wall-clock time ties or moves backwards. Backend thread IDs are runtime references. For built-in OpenRouter execution the reference is the canonical Boxen thread ID, not an upstream provider session handle. Terminal statuses are `completed`, `failed`, `cancelled`, and `interrupted`; the last denotes uncertain execution, not proof that all external work stopped. Active statuses include `starting`, `running`, and `waiting`.

For catalog refresh, pass each response's `next_after` back as `summary_page.after` until it is null. Each page contains `summaries` ordered by acceptance timestamp and run ID. Summaries include a bounded title, run and thread identifiers, resident attachment and import indicators, status, and event sequence. Use `get` for the exact run specification and `watch` for retained events. Older daemons may return the legacy snapshot array to the initial request.

Control acceptance means delivery to the runtime control queue, not confirmed execution of the action. Observe retained control outcomes and the terminal status. Steering and backend responses are not idempotent submissions; do not blindly resend after losing their response. An uncertain earlier run remains `interrupted`; a new message can continue the same thread. The new run records `recovery_notice`, and Boxen passes the uncertainty to the runtime without replaying the earlier work or requiring an acknowledgment ceremony.

An operator can read the executing daemon’s current anonymous conversation
head with `{"op":"thread_head","thread_id":"THREAD_ID"}`. This returns one
run snapshot, including its current native-prompt state when available. A
moved conversation and an identity-bearing conversation reject this request.
The lookup does not reserve a turn. Follow-up admission checks its exact
`after` run again. A steering `control_error` can carry `dispatch:"not_sent"`
when the adapter refused the update before a backend write.

An operator can submit an attributed response with
`{"op":"respond_attempt","id":"RUN_ID","request_id":0,"attempt_id":"ATTEMPT_ID","result":{}}`.
The attempt ID is a fresh lowercase 64-character hex ID. The run journals
the authenticated machine, request ID and a bounded decision category
before enqueueing the response. Arbitrary form values stay out of this
receipt. A repeated attempt ID cannot enqueue another response. Older
daemons reject this operation.

Replay of `response_attempt` establishes retained admission.
`response_write_started` marks the backend write boundary. A subsequent
`request_answered` with that attempt ID establishes that the adapter wrote
the response. `response_refused` establishes local non-dispatch. A terminal
run that has a write-start record without an outcome leaves that write
uncertain. A later answer to the same request does not identify an earlier
attempt unless its record names that attempt ID.

An anonymous Claude Code run can own a held follow-up through
`{"op":"held_followup","id":"PREDECESSOR_RUN","action":"get"}`.
`append`, `edit`, and `release` supply an `expected_revision` starting at
zero. Append and edit carry `contribution` with a stable hex `id`, original
`text`, and any already retained `attachments`. Release names a
`contribution_id`. Operators on each authenticated machine edit or release
their own contributions. A held follow-up combines accepted contributions
in order and retains machine attribution. An exact accepted append retry
recovers the hold without adding its contribution again.

The predecessor journal owns the hold and its revision. A completed
predecessor can admit one fixed follow-up ID through normal exact-`after`
admission. A conflicting head, cancellation, failure, or interruption
returns the held input. A retained claim links any accepted run by its
exact ID through restart. A started receipt establishes acceptance of the
follow-up, whose own journal owns its execution result.

## Runtime capability requirements

`runtime_info` lists each backend's `request_capabilities` and
`activation_capabilities`, alongside the host's runtime configuration. These
describe operations the selected integration supports. Credentials, a concrete
session, and model access still have their own runtime availability.
Boxen's browser control page uses the selected machine's configured entries
for both thread and resident runtime selectors.

`{"op":"runtime_info","run_id":"RUN_ID"}` returns the admitted request's
model, reasoning effort, required capabilities, and the selected backend's
current host declaration. The `observed` field points to the journal sequence
and session data recorded by the adapter. It is null when setup produced no
session evidence. Antigravity also records the selectors reported by its native
session. For OpenRouter the session reference is the retained Boxen conversation.
Historical observations remain readable after the native process exits.
Managed Codex runs with phase evidence also expose a `startup` array, even
when setup never reached a native session. See [Codex startup phases](workloads.md#codex-startup-phases).


A request requiring a capability uses `start_checked` with a nonempty
`spec.required_capabilities` array. A manual resident activation uses
`resident_activate_checked` with a nonempty top-level `required_capabilities`
array. The CLI selects these operations with `--require CAPABILITY,...`. An older
daemon rejects the checked operation instead of accepting a request with ignored
requirements. Boxen rejects requirements outside the selected backend and request
type before creating a run. The accepted capability set is durable and part of
exact retry identity. Its order is immaterial.

| Capability | What the requirement selects |
| --- | --- |
| `live_steering` | Codex and Antigravity can inject input into an active native prompt. |
| `queued_steering` | The built-in inference runtime can queue input at its next inference boundary. |
| `input_responses` | Codex and Antigravity accept responses to native input requests. The request specifies the response shape. |
| `native_session_resume` | Codex and Antigravity attempt to resume a retained native session when one exists. |
| `late_activity` | Codex and Antigravity retain tracked activity that continues after a native prompt ends. Antigravity can also expose a later reply from a tracked wake. |
| `scheduled_handoff` | Resident activations can transfer timing responsibility to Boxen's scheduler and retain the originating run. |

Resident activation directions and mailbox intake have separate operations.
Steering capabilities apply to anonymous requests.

## Handoff completion

An anonymous request whose deliverable is a transfer of execution can use
`start_until_handoff` with
`spec.completion_handoff = {"machine_id":"DESTINATION","request_id":"CHILD_RUN_ID"}`.
The CLI selects this operation through `--complete-on-handoff JSON`. The
destination can be the executing machine or an admitted peer. The exact
requirement is retained with the request and included in runtime context. Older
daemons reject this operation before accepting work.

The runtime reports its own outcome, and a successful parent outcome also
requires a retained receipt for that exact destination and child ID. The
receipt must link the transfer to the current parent run. An absent transfer
fails the condition. An attempted transfer with unknown acceptance leaves the
parent interrupted and its stable request ID available for inspection. A
confirmed transfer lets the parent finish while the child continues to own its
execution outcome.

`boxen_work` uses the authenticated `start_handoff` operation for these
transfers. The destination retains `record.delegated_from` and streams
`handoff_origin`. The machine identity is the authenticated origin of the
declaration. The reported identifiers link the source run, conversation, and
tool call. An exact retry preserves the original source link.

## Anonymous conversation moves

Send `thread_move` to the current machine with a new 64-character move `id`, the
`thread_id`, the latest terminal run ID in `after`, and the target machine key
in `target`. Supply its `address` or use an empty address to use the source's
paired endpoint. Optional `cwd` and `model` values replace the current choices.
An empty `cwd` selects the automatic working area on the destination. If `cwd`
is omitted, the daemon retains the automatic choice or validates the existing
explicit path on the destination. The move preserves the conversation ID,
terminal run journals, retained run artifacts, and message attachments. The
move accepts up to 1 GiB and 16,384 files of retained run history. Attachments
use the existing attachment storage limits.

The destination prepares the directory before the source records the outgoing
move. Once that record exists, the source rejects new turns. An exact retry of
an already accepted run still returns its snapshot. After verifying staged
history, the destination records acceptance and exposes the conversation. A
retry of the same move ID recovers the same acceptance. `thread_placement`
returns the current destination and generation as known to the queried machine.
The first turn on a new machine uses `after` and opens a new native session
where needed. Activity preserves the original execution machine for prior runs.

`thread_workspace` takes `thread_id` and `action` (`list`, `pull`, or `attachment`). List
returns recorded machine and directory references and retained request attachments with an optional
`next_offset`. Pull takes the historical `run_id` and a relative `path` and
returns the local retained file path and original location. The source uses
the current file bytes and a paired route. Attachment takes a run ID and digest
and resolves the retained original on the current machine. Files remain at their original
locations during a move. New anonymous Codex sessions and the built-in runtime
can use the same operations through `boxen_thread_files`.

## Live observation and recovery

`POST /api/watch` uses the same destination envelope, with `request: {"id":"RUN_ID","after":0}`. The response is newline-delimited JSON:

```json
{"events":[{"seq":1,"at":1234,"kind":"status","data":{"status":"starting","detail":"Accepted by executing machine"}}],"snapshot":{},"done":false}
```

The example omits the snapshot fields described above. Each run has its own contiguous sequence starting at one. The executing machine retains events before publishing them. Batches replay retained history, then wait for new events; empty heartbeat batches are normal. `snapshot.last_seq` can be ahead of the current batch during replay. `done` becomes true only when the terminal run's retained events have all been sent. A terminal stream ends; use the catalog to find future follow-up runs in that thread.

Client recovery algorithm:

1. List runs and group by Boxen `thread_id`, preserving catalog order.
2. Replay each selected run in order. Rebuilding a view uses cursor zero; reconnecting an existing view uses its last applied sequence. Persist a cursor only together with the corresponding projection, otherwise reopen from zero.
3. Apply each event once by `(run_id, seq)`, ignoring duplicates and rejecting gaps. Advance the cursor only after applying the event. Show backend-exposed text, thinking summaries, tool activity, and output immediately. Preserve unknown backend payloads for richer clients.
4. On transport loss retain the last observations, mark the machine unreachable, and retry with backoff. Silence alone does not prove completion or failure. Do not resubmit execution to recover observation.
5. On requesting-daemon restart, reconnect using the retained local capability. On executing-daemon restart, replay the retained `interrupted` event for unfinished work. Completed results remain completed. There is no automatic execution retry or failover.
6. Closing the response detaches the viewer; cancel is a separate explicit operation. Periodically refresh the catalog while idle or on reattachment to discover other clients' runs.

Events include `status`, `backend_thread`, `user_message`, `backend` (original app-server notification/request), `control`, `control_error`, `activation_input` (private resident activation data), `resident_tool_result`, `rpc_response`, and `request_answered`. Full backend event payloads are retained; multimodal transport beyond text is not yet implemented. See [workloads](workloads.md) for bounds and runtime behavior.

HTTP 200 means an operation returned a result or a stream was established. HTTP 401 means the local capability is missing/revoked; reopen the control URL. HTTP 422 is a confirmed operation rejection. HTTP 502 indicates an upstream transport failure with potentially unknown acceptance. Malformed requests may return 400. A stream can report `{"error":"..."}` after headers were sent; reconnect using the retained cursor. Do not infer workload failure from an HTTP status.

Native clients may also speak the existing peer protocol directly when they have their own paired machine identity. Its `watch` request is `{"op":"watch","id":"RUN_ID","after":0}` and returns the same batches. The CLI is a working client of that interface. Named residents and continuity operations are described in [residents](residents.md); they use the same routing and ownership contract.

Diagnostic subscriptions, file control, and the authenticated `infrastructure_history` operation are documented in [logging](logging.md). Workload events and bounded infrastructure history remain retained even when diagnostics are off. This slice offers neither offline history replicas nor automatic reconciliation of unknown tool side effects.

## Managed runtime model selection

The operation `{"op":"codex_models"}` returns the selected machine's picker
catalog as `{"models":[{"model":"example-model","label":"Example Model"}]}`.
The destination daemon queries its configured Codex app-server under its
workload account. Use `model` in submissions and display `label` in pickers.
An empty model in a submission selects the machine's configured default.
This query starts no thread or inference turn.

`{"op":"antigravity_models"}` returns the same model and label shape. The
selected machine reads the available IDs from an Antigravity ACP discovery
session under its workload account. The IDs select models independently of
reasoning effort. Discovery sends no prompt and starts no Boxen run.

The operation `{"op":"claude_models"}` reads the destination Claude Code
CLI's initialization catalog under the executing account. It has the same
shape. The default is represented by an empty model on submission. Discovery
sends no prompt and creates no run.

The `claude` backend supports ordinary requests, resident activations, replay,
and cancellation. Its `native_prompt` can alternate between `active` and `ended`
while a run owns an outstanding task and its native wake. A follow-up can
start after the run settles. [Claude Code runtime](claude.md)

## Antigravity ACP

Run snapshots and catalog summaries can include `native_prompt`. On an active
run, `active` permits live steering, `ended` waits for remaining work, and
`ready` allows a fresh ordinary request in the same conversation while the
original native command remains attributable to its earlier run.

The `antigravity` backend uses the same submission, observation, control, and
resident activation operations. The executing daemon exposes its configuration
through `runtime_info`. Antigravity reports questions as `input_requested`
events. A `respond` control carries the event’s exact JSON `request_id`.
For a form (`kind: "form"`), its result can be
`{"action":"accept","content":{...}}` with values from the event’s
`requested_schema`, `{"action":"decline"}`, or `{"action":"cancel"}`.
Older fixed-choice events provide a `choices` list and take a result with an
offered `option_id`. An invalid response leaves the request pending. The
[Antigravity runtime guide](antigravity.md) describes setup and native session behavior.

## Repository observations

An authenticated operator can use `{"op":"repo_probe","id":"RUN_ID"}` on
the machine that executed the run. The probe takes its working directory and
account from that accepted run. The result carries the probe time, branch,
commit, dirty status and any reported upstream divergence. The worktree
reading excludes submodules. Output and execution time are bounded.
The probe produces a current observation without adding a run journal entry.

## Mail activation input receipts

A resident inbox message's `activation_input` carries the assigned run ID.
Its `seq` identifies the retained `activation_input` event when one exists.
A null sequence means Boxen has recorded the assignment and has yet to record
input. A run snapshot carries the same sequence as `activation_input_seq`.
The legacy `presented_in` and `delivery` fields continue to describe assignment.
The receipt describes recorded input preparation. It makes no claim about
reading, comprehension or replies.

## Context observations

Claude Code's main-session input reading appears as `backend_usage` with
`backend: "claude"` and `input_tokens`, inclusive of reported cached input.
A native compaction boundary appears as `backend_compaction` with
`backend: "claude"`, and the reported `trigger` and `pre_tokens` when available.
A subsequent input reading has its own sequence and timestamp. [Claude Code stream schema](https://code.claude.com/docs/en/agent-sdk/typescript#sdkcompactboundarymessage)

For OpenRouter, `context_shortage` records a projection that could not fit the
protected input and exchange. It carries `protected_bytes`, `available_bytes`,
and `configured_bytes`. The existing run status and journal retain the outcome.

## Built-in inference events

The authenticated operation `{"op":"runtime_info"}` reports available runtime kinds and configuration readiness without returning credentials. OpenRouter threads use the existing start/list/control/watch operations; resident creation adds optional `backend` (default `codex`). See [inference](inference.md) for configuration, lifecycle, limits and verification.

Built-in event kinds include `inference_attempt`, `inference_frame` (step plus native event), `inference_exchange_completed` (finish reason and usage), `inference_message` (accepted provider message), `assistant_delta`, `reasoning_delta`, `assistant_message`, `tool_arguments_delta`, `tool_started`, `tool_output`, `tool_result`, `tool_outcome_unknown`, and `context_projection`. Text deltas have an item `id` and `text`; a completed `assistant_message` replaces that item's text instead of appending a second copy. Reasoning items have distinct IDs. Tool events carry a run-scoped call ID; raw provider IDs are scoped by step. Unknown native frames can be retained without becoming accepted context. Resident assistant content remains private activity regardless of event kind.

## Observation sources and external adapters

`{"op":"events","args":{"action":"list"}}` reports owned source health,
subscription positions/lifetimes, and any pending-store incident. Registration,
publication, lifecycle controls, bounded preview, and the optional agent query/action
tools are documented in [the observation implementation](events-runtime.md).
`runtime_info.observations` declares the protocol, JSON input boundary, delivery
paths, pending-store bound, and native-session tool-registration limitation.

Accepted run records optionally include `observations`, containing exact prepared
batches with source/subscription generations, timestamps, sequence ranges,
health, explicit gaps, and source-authored data. The shared run stream additionally
retains `observation_batch`, `adapter_call_started`, `adapter_call_result`, and any
`observation_incident`. Missing adapter results remain unknown, not commands to
replay. Anonymous responses and resident private narration keep their existing
contracts. Internal collection/batch timers are inspectable scheduler records;
source/subscription controls manage their policy rather than ordinary schedule
editing. [Scheduling](scheduling.md) remains available independently of streams.

## Messaging connector instances

`{"op":"messaging","args":{"action":"list"}}` advertises the bundled Boxen
transport and owned external instances. The common inbox/send/status operations,
operator configuration, native intake, cursor acknowledgments, dispatch claims,
service outcomes and health are described in [messaging](messaging.md). Instances
scope native accounts, credentials and resident bindings; a provider type is not
a singleton bot or a universal routing namespace. This extends API version 2;
legacy mailbox endpoints retain their original behavior.

## Resident definitions

`resident_definition` accepts an `args` object with `action`: `list`, `get`, `history`, `create`, `update`, `instantiate`, `instances`, or `apply`. It follows the same authenticated destination envelope and shared operator access as resident operations. See [resident definitions](resident-definitions.md) for exact inputs, immutable revisions, manual propagation and runtime pinning. Existing resident, mailbox, scheduling and run APIs operate on instances without a class-specific execution path.

[Resident promotion](resident-promotion.md) preserves an existing native Codex conversation and supplies resident operations through a scoped MCP bridge. The new identity uses ordinary resident/mailbox APIs; historical run records remain unchanged.

## Built-in inference health and continuation

`{"op":"inference_health","offset":0}` returns host-wide operator-visible coalesced incident
rows with pagination. Recent failures can include `failure_stage` and
`failure_code` in addition to the incident category and HTTP status.
`{"op":"inference_resume","failed_run_id":"FAILED_RUN_ID","id":"NEW_RUN_ID"}`
accepts an explicit continuation in the same canonical conversation. The source
must remain its latest interrupted built-in run; stable exact IDs are retry-safe.
Neither operation replays historical effects or delivers private narration as
mail. See [inference incidents](inference-health.md) for classification, agent
context, recovery semantics and limits.
