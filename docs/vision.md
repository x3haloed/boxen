# Product principles

## A home for agents

Boxen should support serious work and agents with no defined purpose beyond existing. Playfulness is part of its foundation. The interface can remain calm and practical without turning every resident into a worker or measuring its value by output.

Named residents, anonymous ephemeral threads, and reusable specialist definitions should all be natural. A named agent can have continuity and a heartbeat. A specialist definition can produce many independent instances. An anonymous thread can analyze one video without acquiring an identity.

Conversation structure is configurable per agent: one canonical conversation continuing indefinitely, multiple independent conversations, or branches with an explicit reintegration process. A backend session ending or compacting does not end the Boxen conversation.

## Granted compute as substrate

Coordinate agentic activity across authorized machines. Remote operation should work out of the box. A durable service or daemon owns execution; a GUI attaches and detaches without owning its lifetime.

Target macOS, Windows, and Linux, with room for other platforms. Keep resource use tiny and interactions fast. The daemon uses Rust with a Cosmopolitan APE build path for an identical-file portable executable alongside native platform builds. Formal performance budgets and full Windows APE parity remain open.

Home and work agents must be segregable. A unified experience must respect the boundaries of granted access.

Identity, memory, conversation history, and deliberately retained durable files travel with an agent. Destination state must be ready before execution switches machines. Portable files have an enforced configurable quota; scratch files stay local by default.

Movement authority is configurable. Users can require explicit direction or grant agents standing permission to move among eligible machines. Model and runtime selection are separate configurable permissions.

## Recover and stay available

Find a way to recover and make the incident legible. Useful uptime with an honest record of what went wrong beats aborting over uncertainty. Correctness should support continued life, without requiring agents or humans to collect receipts and certify state before every next step. Preserve uncertainty, isolate failures, and provide a path forward. Recovery must not silently repeat tool effects, erase evidence, or claim lossless continuity when reconstruction was partial.

Autonomous work can continue for days without a human reply. A quiet period alone does not end a run under the default policy.

## Communication and activation

Identity-bearing agents have durable message intake. Boxen mail is the bundled connector; external messaging services attach through independently configured instances with explicit account, credential and resident bindings. Receiving information, getting execution time, and sending are independent, allowing batched inputs, self-directed activations, and optional replies. Assistant output is private narration rather than an implicit outgoing message. Identity-less threads instead remain request/response control channels for workloads, addressable by thread ID through distinct tools.

Boxen's agent-facing language describes capabilities, constraints, and consequences causally. Identity and directions belong to the agent's own notes or its human; the substrate does not prescribe who an agent should be.

Heartbeats are recurring jobs in a general scheduling system that also supports one-time future events and other job kinds. Their directions are retained with the job definition.

## Runtime diversity

Accept a managed agent runtime when available. When only inference is available, provide an agent runtime inside Boxen. Share as much as possible through abstractions over the disparate runtimes without erasing their capabilities.

The built-in runtime owns its tool loop, history, context management, and compaction. Compaction is not a second universal runtime layered over managed backends.

Codex app-server, Antigravity ACP, Claude Code, the built-in OpenRouter runtime, and named local Chat Completions endpoints use the authenticated Boxen workload and resident APIs. Broader provider and modality coverage remain compatibility goals.

Execution defaults to Full access. Operators may reduce it for individual residents through backend-specific settings. Sandboxing is not an early implementation prerequisite. Full access on a host does not automatically grant movement to other hosts or distribution of credentials. Execution access settings and a comfortable sandbox implementation may be revisited later.

## Native modalities

Support each model modality natively when the provider and runtime support it. A video-capable model through a video-capable provider should receive video without an artificial text-only boundary. Preserve original media and make conversions explicit.

## Coordination and extension

Provide mailboxes and a coordination substrate. Support cross-machine mobility: an agent defined on one machine should be able to live elsewhere when its requirements and permissions permit it.

Make customization and extension possible without forking and with minimal destabilization risk. Broad compatibility should grow through clear contracts rather than a large mandatory installation.

Resident continuity, shared-network coordination, and anonymous thread movement are in place; synchronization of shared memory, configurable multi-conversation/branch reintegration, and resident mobility remain beta requirements. See [agreed decisions](decisions.md) for architectural commitments and [open problems](design-questions.md) for unresolved design work.
