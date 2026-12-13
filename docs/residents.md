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

## Execution access

Open **Agents** in the desktop workspace and use the **Access** menu under a resident. The web control page also offers access during creation and in the resident editor. The executing daemon supplies the choices. Older daemons without the catalog have no picker. Upgrade the daemon and desktop together. A saved change applies to future accepted activations, including scheduled and mailbox runs. A running or already accepted activation keeps its snapshot. Stop active work separately if needed.

| Backend | CLI and API value | Behavior |
| --- | --- | --- |
| All | `full` | Default, including existing residents and anonymous work. Preserves prior host and runtime behavior. |
| Codex | `ask` | Workspace write. Escalations go to the user. |
| Codex | `auto-review` | Approve for me. Codex reviews escalations and can grant or deny them. |
| Codex | `workspace` | Workspace write with escalation requests disabled. |
| Claude Code | `dont-ask` | Starts or resumes with `dontAsk` and without Boxen bypass flags. Already allowed operations remain available. |
| Antigravity | `deny-requests` | Cancels native ACP permission prompts. Interactive questions still reach the operator. Unprompted operations remain available. |
| OpenRouter and named Chat Completions | `conversation` | History, mailbox reads and inline continuity only. No shell or file tool. |

Reduced Codex activations check the returned sandbox, network setting, extra write roots, approval policy and reviewer before sending a turn. A missing or incompatible response stops activation. The workspace policy can still allow reads outside the workspace and writes to temporary locations. Automatic review can approve operations outside the sandbox. Boxen skips assigned browser attachment and its host-wide automatic computer and browser approvals in these modes.

All reduced modes restrict Boxen tools to reading the resident inbox, inline continuity and built-in history where available. This removes host file imports, delegated work, scheduling, outgoing messaging and other host tools. A retained native thread can still list older tools. Boxen checks calls again on dispatch. Native services, previously granted rights, ambient credentials and third-party tools have their own policies. These controls alone do not isolate an untrusted resident from a shared operating-system account. Use separate host isolation when required.

For example, read the current revision and change a Codex resident using the executing node's address and public key.

```sh
boxen resident-get HOST:PORT PUBLIC_KEY RESIDENT_ID
boxen resident-update HOST:PORT PUBLIC_KEY RESIDENT_ID EXPECTED_REVISION --access ask
```

The same flag works on `resident-create`. Set `access` in the creation spec or revision-checked update patch. Omission preserves prior settings on updates. An unsupported combination fails validation. Resident definitions support an explicit access field. Runtime descriptions advertise `resident_access_modes`. Resident operator responses include `access_modes` and the selected `access`. The accepted activation records its resident policy. Avoid using older daemon builds with reduced-access state as they predate enforcement.
