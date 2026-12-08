# Runtimes, built-in inference, media, and health

Boxen executes workloads and residents through both **managed agent CLIs** (Codex app-server, Claude Code, Antigravity ACP) and its **built-in inference runtime** (OpenRouter and operator-configured local Chat Completions endpoints). Code in `src/runtime.rs`, `src/inference.rs`, `src/media.rs`, `src/inference_health.rs`, `src/codex.rs`, `src/claude.rs`, `src/antigravity.rs`, and `src/reasoning.rs` is authoritative for schemas, wire formats, and limits; this document preserves the design intent and invariants behind them.

## Unified execution and settlement invariants

- **Host-authoritative execution:** The executing daemon owns run journals, event sequences, tool dispatch, and recovery across all five backends. Each host uses its own locally installed CLIs and locally stored credentials—credentials are never automatically copied between peers.
- **Prompt return ≠ settled run:** A run settles only when its owned work settles, is durably handed off to another owner, or is recorded uncertain after interruption.
  - **Codex & Claude Code:** Background commands, subagents, or late tasks can outlive a single prompt turn; quiet periods alone do not prematurely settle known outstanding work.
  - **Antigravity ACP:** Reactive waits (timers, subagents, non-daemon background tasks) keep a run active until settled, whereas long-lived daemon commands (`IsDaemon: true`, e.g., dev servers) do not block turn settlement.
- **Native continuity vs. reconstruction:** Managed backends preserve native sessions when resumable. If a native session is unavailable or moved across hosts (`src/thread_move.rs`), Boxen reconstructs context from its canonical journal with explicit reconstruction limits and never replays historical tool effects.
- **Claude Code history import across compaction.** Boxen follows locally recorded session lineage at compaction boundaries to recover the active branch's original user and assistant text. An unavailable linked prefix prevents publication of a partial snapshot.
- **Host execution context & approvals:** Workloads execute under Full access by default; macOS root services launch user-session workloads in the owning login session when needed so desktop/local CLIs work honestly. Host-wide computer/browser tool-approval settings (`src/tool_approvals.rs`) apply uniformly across clients without adding an unrequested general sandbox.
- **Reasoning effort:** Stored on threads/residents and captured at run acceptance (supported by Codex, OpenRouter, and Antigravity; unsupported backends reject non-default values explicitly rather than silently downgrading). Edits affect future runs only and never start inference; a captured request is provenance of what was asked, not proof of provider effort spent.

## Built-in inference runtime

- **Daemon-owned loop, disposable transport:** The daemon owns conversation history, tool dispatch, cancellation, and recovery while HTTP/SSE exchanges stay stateless and disposable (`src/chat.rs`). Both built-in and managed runtimes share the same daemon-owned continuity, mailbox, and work tools in `src/agent_tools.rs`.
- **Prompt-prefix cache stability:** Provider prefix caches match tokens from the start of the input, so any mutation before history forces full reprocessing. Keep stable system instructions, tool definitions, and retained history deterministic and ordered; place changing per-run and context-view metadata (timestamps, run IDs, watermarks, incident notices) **after** projected history and outside accepted conversation state. Separate thread-stable OpenRouter session IDs keep workload and summary inference distinct.
- **Accepted state & unknown tool effects:** Streaming deltas are observable live, but partial provider output is never accepted conversation state before a supported completed projection. If interruption leaves a tool call without a recorded result, that outcome stays explicitly unknown—context repair never re-dispatches the historical call.
- **Operator-configured local Chat Completions endpoints:** Loopback endpoints (`chat-completions:NAME`) share the built-in loop while keeping OpenRouter-specific routing, credentials, session IDs, and PDF controls isolated to OpenRouter. Only the host operator declares endpoint URLs (peers cannot inject arbitrary URLs or steal proxy/auth headers). Running inference servers out of process keeps the portable APE dependency-free. Disconnecting an HTTP exchange closes Boxen's side but is not proof that the server aborted generation.
- **No blind transport retries:** HTTP/transport rejections are recorded as failures rather than retried blindly; bounded recovery is limited to explicit reasoning-runaway aborts and truncation handling so provider errors cannot trigger runaway loops or duplicate side effects.

## Native media reading

- **Bytes retained before reference acceptance:** `src/media.rs` retains immutable original bytes inside Boxen storage before accepting the tool-result reference in the same journal entry, so interruption before the next inference exchange cannot lose the attachment and later edits/deletions of the source file cannot alter history.
- **Truthful multimodal projection:** Prompt projection expands validated snapshots with tool provenance rather than attributing tool output to a human or flattening media into opaque text. Missing or damaged retained bytes yield a legible availability notice without silently rereading the original path or re-running the call.
- **No silent OCR fallback:** Native PDF inputs stay native PDFs; text extraction or conversion must be an explicit operation.
- **Managed runtimes own their own modality chains:** Codex, Claude Code, and Antigravity keep their native file/image tools rather than running a second media loop around them.

## Inference health and automatic payment cooldown

- **Journal projection, not a second store:** Owner/network-scoped coalesced inference health (`src/inference_health.rs`) is projected directly from retained run journals rather than maintaining a separate incident database or fabricating mailbox messages.
- **Honest resolution:** Repeated failures coalesce by category; a later completed run resolves active health without relabeling earlier failed runs as successful. Raw provider error bodies and secrets are never exposed in summaries.
- **Payment cooldown without billing probes:** Repeated HTTP 402 rejections trigger an automatic host/conversation/backend/model cooldown derived from retained journal evidence so automatic schedules, observations, and mail activations stop hammering a depleted balance—while durable mail intake, unclaimed schedules, and pending observations remain safely queued. Cooldown never probes the provider to test balance recovery; explicit continuation starts a fresh run without replaying historical prompts, tool calls, or mail.
