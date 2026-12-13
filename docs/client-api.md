# Client API contract

The daemon owns all execution, discovery, replay, and control through its authenticated local HTTP and Noise peer protocol (`src/web.rs`, `src/operator.rs`, `src/protocol.rs`). This document captures the invariants every client—official desktop, CLI, provisional web page, or custom GUI—must rely on and preserve.

## Authority and client independence

- **First-class custom clients:** Any client speaking the authenticated loopback API can discover peers, residents, definitions, threads, mailboxes, schedules, and health without depending on the official desktop app or browser storage.
- **No credential custody in clients:** Clients hold only the local daemon's loopback bearer token (kept out of URLs, query strings, logs, and browser history). Provider API keys and peer private keys stay on the executing daemon.
- **Human identity is daemon-derived:** The human correspondence identity (`client:MACHINE:MACHINE`) derives from the local daemon's public identity and is discoverable from daemon status rather than invented in client storage.

## Submission, idempotency, and controls

- **Exact client-generated IDs:** Clients generate durable request/run/message IDs before submitting. Repeating the exact ID and payload recovers the accepted outcome idempotently; reusing an ID with different parameters is rejected.
- **Uncertain response ≠ rejection:** A transport timeout, reset, or client restart after sending a request does not prove the daemon rejected it. Clients preserve the pending exact ID and reconcile via status/list/replay—never silently minting a fresh ID to resubmit.
- **Control acceptance ≠ confirmed effect:** Cancel, steer, and input-response operations acknowledge receipt, not guaranteed backend compliance. Steering and input responses are non-idempotent and must never be replayed automatically after an uncertain transport failure.
- **HTTP status ≠ workload outcome:** An HTTP `200` on run inspection can carry a `failed` or `uncertain` workload status; clients distinguish transport/API rejection from execution outcome.

## Reasoning settings

Model catalogs include the reasoning choices advertised by the executing runtime. Codex reports them per model. Antigravity can report the options after selecting a requested model in an isolated catalog session. OpenRouter reports the effort values Boxen can send, with support determined by the model and provider. Persistent is a native Codex choice wherever the catalog advertises it.

A new anonymous thread can set reasoning with its first submission. Existing threads and residents save changes through their daemon-owned, revision-checked settings. Saving a setting leaves active execution and drafts alone, and later accepted runs capture the saved mode.

## Observation, replay, and detachment

- **Viewer lifetime never owns run lifetime:** Closing, refreshing, or detaching a client never cancels or pauses execution on the executing daemon.
- **Ordered, deduplicated replay:** Every run journal assigns monotonically increasing sequence numbers. Clients apply events once per `(run_id, seq)`, resume from the last retained sequence after disconnect, and treat sequence gaps or stale viewer generations as explicit resync conditions rather than silently merging or dropping frames.
- **Observation never mutates execution:** Listing, watching, paging history, opening resident activity, or refreshing peer membership never starts inference, sends mail, or repeats side effects.
- **Live updates stay off the UI thread:** Network I/O, streaming, and polling run asynchronously from presentation so unreachable peers or slow streams never freeze interaction or overwrite unsaved drafts.

Managed prompts put Boxen context before the request author's words, with a boundary that remains visible when native runtimes join text blocks. A mailbox activation is Boxen's own envelope around correspondence, so its boundary names Boxen. The canonical user message records the original request. Managed runtimes reuse the execution-account context while a completed run establishes it in the same native session. Observed compaction, rebuilds, and uncertain outcomes cause Boxen to supply it again. Resident instructions remain available on each managed activation.

A native import brings a brief arrival note about the source, what history came along, and the current machine and Boxen connection. If an attempted continuation ends before the journal establishes model activity, the next continuation can still receive the note. Once model activity is retained, later continuations omit it.

A person-authored request receives the executing host's local day and time in its current-run context. Boxen uses prior accepted messages and known source timestamps from native imports to report elapsed time. Resident activations also receive local day and time. When a batch includes mail from a known person, Boxen reports the elapsed time since that sender’s previous retained message. For a promoted thread, the earlier anonymous request counts for mail from the same operator machine when there is no prior mail from that sender. Scheduled wakes do not count as messages from the person. A resident knows the network's operator by the sending machine's label, or by name when the host's data directory has a one-line `person-name` file. Ordinary thread requests keep the neutral "request author", since another agent can also start a thread.

Claude Code can queue one steering message while a native prompt is active. The running prompt continues. Boxen records the message as conversation input when Claude acknowledges it and reports a refusal or uncertain dispatch separately. Resident activations use mailbox communication.
