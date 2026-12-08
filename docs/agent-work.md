# Agent-facing work and non-resident thread history

Boxen exposes two distinct agent-facing discovery/coordination surfaces over its existing daemon authorities: **machine work tools** (`boxen_machines`, `boxen_work`, `boxen_thread_files` in `src/work_tools.rs`) and **non-resident cross-thread history** (`boxen_threads` in `src/thread_history.rs`). Both remain strictly separate from resident mailboxes and correspondence.

## Machine work (`boxen_machines`, `boxen_work`, `boxen_thread_files`)

- **Project existing authorities, never a second task registry:** Work tools project existing machine membership, run journals, controls, workspaces, and content-addressed attachments across anonymous and resident workloads. Machine/runtime capability declarations report host configuration, not proof that credentials or permissions will succeed.
- **Deterministic addressing & no blind broadcast:** Request labels derive deterministically from canonical conversation receipts; exact retries preserve immutable input rather than minting duplicate runs. Destination inference reads retained receipts while an explicit machine selector remains authoritative—work is never broadcast blindly across the network.
- **Honest control & detachment:** Network failure during observation does not imply workload failure; acceptance does not imply completion; uncertain control calls (cancel, steer, answer) never replay automatically. Child runs have independent lifetimes with explicit handoff provenance, and cancelling a parent before dispatch never kills an already-accepted child.
- **Retained attachment integrity:** Attachments retain immutable verified bytes before dispatch so source edits cannot mutate in-flight work.
- **Bounded pagination & per-run MCP bridges:** Progress, events, and thread files paginate with explicit truncation and UTF-8-safe cursors. Managed runtimes receive the appropriate run-scoped MCP bridge (`Resident`, `Anonymous`, or `CodexWork` in `src/resident_bridge.rs`) at start/resume without reconstructing native conversation history.

## Non-resident cross-thread history (`boxen_threads`)

- **Read-only discovery without side effects:** Provides `list`, `search`, and turn-oriented `read` over run journals across all five backends (`codex`, `claude`, `antigravity`, `openrouter`, `chat-completions:*`) without mutating sources, replaying effects, or maintaining a second mutable index. Tool exposure is gated by `BOXEN_EXPERIMENTAL_THREAD_CONTINUITY=1`; the operator `thread_history` API remains independently available.
- **Strict non-resident isolation:** Any thread with any run carrying a resident attachment or `resident_id` (direct or promoted) is never listed, searchable, readable, or included in session-start orientation. Resident activations never expose or accept `boxen_threads`. The calling thread is also excluded to prevent self-echo.
- **Head-and-tail truncation & honest partial coverage:** Bounded transcript reads preserve both opening intent and late reversals (eliding the middle explicitly). Network search stays useful when some peers are unreachable by explicitly flagging incomplete host coverage rather than pretending the unqueried history is empty, and peer search requests never re-fan-out.
- **One-time session-start orientation:** Orientation context is injected only on the opening run of a new non-resident thread (`after` absent and `id == thread_id`) so subsequent follow-ups preserve stable prompt prefixes.
