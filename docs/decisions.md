# Agreed design decisions

These decisions record the architectural commitments behind Boxen and the rationale for choices that are not obvious from code alone. Later beta requirements remain binding even when current implementations cover simpler cases. See [product principles](vision.md) for values and [problems to solve](design-questions.md) for unresolved areas.

## Packaging, GUI ownership, and framework choice

- **Single portable daemon:** Prefer one self-contained Rust executable with no installed runtime dependency. Cosmopolitan APE provides an identical-file ARM64/x86-64 binary alongside native platform builds (`boxen.exe`, native macOS/Linux binaries).
- **Separate desktop executable:** The official GUI is an independent Rust Cargo package (`desktop/`) so window-system and GPU dependencies never enter the portable daemon graph. It attaches strictly through the authenticated daemon API. Alternative and user-generated GUIs are first-class clients and never depend on the official GUI or browser storage. The embedded loopback HTML page remains provisional.
- **User-directed UX & Grid workspace:** The user primarily directs GUI design. The desktop evolved from an initial `egui_dock` docking tree into a custom two-row tiled Grid workspace with a Watchlist sidebar, shared global preview/pin semantics, command palette, Mail, Agents, Campfire, and activity views (`egui_dock` remains only for one-time migration of legacy saved layouts).
- **Why `eframe` / `egui` over alternatives:** Chosen for native macOS/Windows/Linux support, custom drawing, `wgpu` rendering, AccessKit accessibility, and small application-owned state. **GPUI Kit** is a strong alternative for heavy rich-text/virtualized UI but brings a broader component framework than Boxen needed; **Iced** would have required more custom layout/pane composition from scratch. Event-driven repaints keep idle CPU negligible.
- **Upgrades:** Manual local build-and-replace scripts handle developer installations today ([local upgrades](local-upgrades.md)); automatic idle-point upgrades with delta payloads remain planned ([installation and upgrades](research/installation-and-upgrades.md)).

## Unified runtime contract and why custom Rust adapters

Codex app-server, Antigravity ACP, Claude Code, the built-in OpenRouter runtime, and named local Chat Completions endpoints share one authenticated execution contract:

- **Acceptance and observation:** Accepted requests carry a durable identity, placement, and runtime selection; exact retries recover the request. The executing daemon owns the run and ordered journal; viewers detach and reconnect without stopping work or duplicating events. Backend-exposed activity streams as it arrives with explicit incremental-vs-aggregate provenance.
- **Settlement and control:** Boxen owns run lifecycle. A run settles only when its owned work settles, is durably handed off to another owner, or is marked uncertain after interruption—never merely because a native prompt call returned or went quiet while known background work remains active. Controls distinguish acceptance from confirmed execution.
- **Continuity and capabilities:** A Boxen conversation, a run, and a native session have distinct lifetimes. Required capabilities resolve at acceptance rather than silently degrading requested behavior.
- **Why Boxen builds its own small Rust inference adapters rather than adopting an SDK:**
  - TypeScript runtimes (Vercel AI SDK, Pi, OpenCode) would force a mandatory Node/Bun execution dependency contrary to the single portable daemon goal and conflate SDK/UI message types with Boxen's durable replay journal.
  - `aisdk-rust` (`lazy-hq/aisdk` 0.5.2) had concrete fidelity blockers for Boxen's requirements: string-only `UserMessage` and Chat wire `Option<String>` (blocking native multimodal blocks), lossy reasoning replay (flattening reasoning to `[Reasoning]:` text or dropping `encrypted_content`/IDs), non-serializable `TypeId`-keyed `Extensions`, dynamic-model capability bypass, and an internal tool loop that competes with Boxen's journal and cancellation ownership.
  - Managed CLIs (Codex app-server, Claude Code, Antigravity ACP) are integrated directly over their native protocols rather than through secondary wrappers or SDK fallbacks; they own their native modality tools and model-input pipelines.

## Resident identity, definitions, and continuity

- **Configurable conversation structures:** Residents support one canonical conversation continuing indefinitely across runtime sessions and context windows; multiple independent conversations per identity and branch reintegration remain beta requirements.
- **Immutable versioned definitions:** [Resident definitions](residents.md#resident-definitions) initialize independent resident instances without shared mutable continuity or automatic background propagation. Updates reach existing instances only through explicit field-selected manual application with a revision check. Workload completion never disposes of an instance.
- **Portable continuity vs. local environment:** Identity, memory, conversation history, and deliberately retained portable files belong to the resident; machine-local files and runtimes do not follow automatically. Destination state must be ready before execution switches hosts, and a canonical conversation has one active execution owner at a time. Anonymous cross-host conversation movement uses conversation reconstruction; resident mobility and faithful native-session transfer remain unverified ([managed-session portability](research/managed-session-portability.md)).
- **Deliberate durable storage:** Agent-owned portable files use a configurable quota so retention stays intentional without unbounded synchronization cost; scratch files remain local, and conversation history/attachments are budgeted separately.
- **Model & reasoning settings:** Revision-checked updates can change an OpenRouter resident's model for future runs while preserving canonical history and provenance (managed sessions retain their native model). Reasoning effort is a separate setting (supported on Codex, OpenRouter, and Antigravity) that applies to future runs without starting work or switching sessions.

## Authority, execution access, and shared machine network

- **Full access by default:** Full remains the default for all backends. Operators can [reduce resident access](residents.md#execution-access) for future activations. Movement authority and credential distribution remain separate from host execution access. Host-wide computer/browser tool-approval preferences and activation-scoped MCP bridge policies do not replace that baseline.
- **Shared machine network:** Pairing admits a machine into one user's network with propagated membership and full mutual operator access to existing agents and threads ([network](network.md)). Stored `owner` keys remain provenance rather than an access barrier between network members. Private keys and credentials never replicate automatically. Network-wide guest ACLs, WAN/NAT traversal, resident relocation, and full history replication remain separate work (single-resident invited access is handled separately by [guest chat](guest-chat.md)).
- **Unreachable hosts & delivery honesty:** Always distinguish local acceptance/queuing, destination acceptance, delivery, and comprehension. Describe unreachable hosts as unreachable rather than offline, and never treat lost contact as proof of failure or completion.

## Recovery favors availability

Prefer continued availability with a durable, legible incident record over blocking on uncertainty. Never require manual acknowledgment or receipt-verification ceremonies before accepting new work. Keep interrupted outcomes and side-effect uncertainty intact without automatically replaying potentially completed effects. An unresumable managed session may be replaced beneath the same canonical Boxen conversation with explicit reconstruction limits; malformed records are isolated rather than taking healthy workloads offline.

## Communication, scheduling, and observations

- **Identity determines communication:** Identity-bearing agents have mailboxes by default (receipt, activation, and explicit sending are separate; assistant text is private narration, never auto-delivered). Identity-less threads retain ordinary request/response semantics via distinct thread tools. Temporary shared group rooms exist as opt-in [Campfire](campfire.md); durable cross-host mail rides the [shared network](network.md).
- **Pluggable messaging instances:** Boxen mail is the bundled transport behind a shared intake/send/status contract; external services (Discord, Guest Chat, custom addons) attach as independently configured instances with explicit account/credential/resident bindings and separate operator permission vs. resident attention ([messaging](messaging.md)).
- **Heartbeats are ordinary scheduled jobs:** One general [scheduler](scheduling.md) handles one-time and recurring jobs with saved directions, coalescing, and busy deferral rather than a separate heartbeat subsystem.
- **Bounded observation streams:** [Observation streams](events.md) separate collection, bounded buffering, presentation, and activation so resource containment never depends on agent intervention. Activity-scoped expiry is the default for agent-created subscriptions, and game/domain integrations live in external adapters.

## Causal agent-facing language

All Boxen-authored runtime context, tool descriptions, errors, and recovery notices describe causes, mechanisms, and consequences rather than issuing imperatives. Identity and directions come from the agent's own notes or its human; Boxen supplies affordances and truthful operating context. Narrow imperative exceptions require concrete evidence that causal wording failed, with documented rationale and scope.

## Compaction preserves original voice

Built-in [compaction](compaction.md) supports an optional summary-free (`verbatim`) mode alongside summary mode so residents can preserve access to exact original wording without another voice rewriting their past. A summary-free policy never silently falls back to summarization, helper text never impersonates original history, and archival retention, prompt inclusion, retrievability, and model recall remain distinct claims.

## Diagnostics stay separate from journals

Structured daemon diagnostic logging is opt-in, off by default, hot-configurable, lazy when disabled, non-blocking with explicit drop counters, and completely separate from authoritative workload/correspondence/timing journals (see `AGENTS.md`).
