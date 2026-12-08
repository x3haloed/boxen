# Residents, definitions, promotion, and history imports

A resident is a named agent with durable identity, continuity, and a mailbox—welcome whether or not it has a job. Code in `src/residents.rs`, `src/resident_definitions.rs`, `src/promotion.rs`, `src/runtime_policy.rs`, `src/thread_import.rs`, `src/claude_history.rs`, and `src/transcript_import.rs` is authoritative for schemas, limits, and CLI/API operations; this document preserves the product intent and invariants.

## Resident continuity and boundaries

- **Creation starts no work:** Creating or updating a resident initializes durable identity/memory state and registers its mailbox without starting inference or sending messages.
- **One canonical thread per resident:** Residents work across Codex, Claude Code, Antigravity, OpenRouter, and named Chat Completions endpoints under one canonical conversation that outlives individual backend sessions.
- **Portable continuity vs. local files:** Identity and memory (`boxen_continuity`) are bounded by an explicit quota to keep continuity deliberate—not as an OS sandbox or total disk cap. Machine-local workspaces do not travel automatically, and copying files alone does not establish safe cross-host handoff.
- **Revision-checked model & continuity updates:** OpenRouter residents accept revision-checked model changes for future accepted runs while preserving canonical history and historical source-model provenance; managed-session residents retain their session model. Updates never start inference or replay prior effects.
- **Availability-first recovery:** Interrupted activations leave explicit uncertainty and never gate the next message behind manual acknowledgment. Damaged resident records are isolated rather than taking healthy residents or anonymous threads offline.
- **Instantaneous activity metadata:** `thread_activity` reports bounded current run/workspace state as an instantaneous snapshot, never a distributed lock or execution lease.

## Resident definitions

- **Immutable versioned templates:** Definitions (`src/resident_definitions.rs`) initialize independent resident instances without shared mutable memory or automatic background propagation.
- **Explicit manual application:** Updating an existing instance requires naming an exact definition revision, explicit replacement fields (never silent merges), and an expected resident revision. Memory changes only when explicitly selected.
- **Post-execution pins:** Once a resident has accepted execution history, `backend`, `cwd`, and `model` remain pinned (whereas `reasoning_effort`, name, identity, memory, quota, and `auto_activate` can still be updated). Definition provenance records which fields were applied, not continued equality after local edits.
- **Retry & failure isolation:** Idempotent creation retries return the evolved instance without resetting continuity, even if definition storage becomes unavailable. Workload completion never disposes of an instance.

## Resident promotion

- **In-place identity attachment:** Promotion (`src/promotion.rs`) attaches an identity and mailbox to an existing Codex or Claude Code thread without running inference, rewriting historical narration into mail, or seizing external writers.
- **Why a per-run MCP bridge is used:** Codex registers dynamic tools only at session creation; resuming an existing native thread cannot inject new dynamic tools. Promoted Codex and Claude Code activations attach a run-scoped loopback MCP bridge (`src/resident_bridge.rs`) with an activation-scoped approval policy limited to the bridge—without modifying global Codex config or silently reconstructing the native session.
- **No silent rewriting of prior state:** Existing anonymous schedules or observation subscriptions are not silently converted; operators pause or manage them explicitly. Post-promotion direct anonymous starts/steering reject cleanly, and bridge call/result receipts stay in the run journal with explicit unknown-outcome preservation.

## Operator runtime policy and staged preparation

- **Captured per accepted run:** Host runtime-policy settings (`src/runtime_policy.rs`) are validated and captured on acceptance—covering workload and summary inference without hidden fallback. Invalid policy files reject rather than silently falling back to defaults.
- **Explicit `null` means uncapped:** Budget fields (`max_exchanges`, `max_message_sends`, `max_output_tokens`, `inference_idle_timeout_seconds`) distinguish omission (default) from explicit `null` (no Boxen cap); a `null` output cap omits the provider output-limit field rather than inventing a large number.
- **Shared outgoing message budget:** Outgoing message attempts across built-in and managed runtimes—covering `boxen_send_message`, `boxen_messages`, and `boxen_campfire`—reserve against the run journal so rejected excess attempts stay legible, never dispatch, and never gate future activations. This is an application-level burst guardrail, not an OS sandbox.
- **Staged migration provenance:** Original migration archives are evidence, not accepted conversation or endorsed durable memory. Preparation never starts inference or auto-enables external connectors.

## Native thread import and text-history import

- **Native thread import (`src/thread_import.rs`, `src/claude_history.rs`):** Snapshots an existing host-local Codex or Claude Code conversation as an identity-less Boxen thread without starting inference, creating a resident, seizing external writers, or claiming cross-host session transfer. Atomic staging rejects partial/mutating reads. A `completed` import means the snapshot was accepted—not that source work succeeded or that hidden reasoning was preserved losslessly. Follow-ups resume the original native session and fail visibly if missing rather than silently reconstructing.
- **Source-attributed text import (`src/transcript_import.rs`):** Seeds an empty OpenRouter resident conversation directly through the run journal without inference, tool effects, or correspondence delivery. Original user/assistant roles remain exact (tool-looking text stays text, unknown source model stays `null`, no summarization rewrite), and provenance distinguishes imported assistant words from the current model. Never overwrites or appends to a non-empty conversation, and exact-ID retries survive resident evolution without resetting continuity.
