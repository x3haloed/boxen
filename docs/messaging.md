# Messaging, mailboxes, attachments, and connectors

Boxen separates identity-bearing correspondence from anonymous workload control and routes both bundled Boxen mail and external messaging services through one durable correspondence authority (`src/mailbox.rs`, `src/messaging.rs`, `src/message_policy.rs`, `src/attachments.rs`, `src/discord_connector.rs`, `src/discord_gateway.rs`).

## Identity determines communication

- **Residents always have mailboxes:** Identity attachment—not a per-agent toggle—determines the communication contract. Receiving messages, waking for activation, and sending replies are independent operations: an activation can consume a batch, run without incoming mail, or finish without sending any reply.
- **Private narration never auto-delivers:** Assistant output is private execution narration visible to authorized observers, never automatically delivered to senders or rooms. Outgoing communication requires explicit tool calls (`boxen_send_message`, `boxen_messages`, `boxen_campfire`).
- **Ephemeral threads stay request/response:** Identity-less threads remain workload control channels addressed via distinct thread request/result tools (`boxen_thread_request`, `boxen_thread_result`), preserving reliable ordinary workloads without forcing mailbox semantics onto them.
- **Acceptance ≠ delivery ≠ comprehension:** Source queuing, destination mailbox acceptance, external service receipt, and resident reading/comprehension are distinct facts. Mail arriving during an active run queues for a later batch; interrupted batches stay uncertain and never gate new work.

## Instance-scoped connectors and external addons

- **No provider-wide singletons:** Provider types (`discord`, `guest_chat`, custom addons) never imply one global bot, credential, or routing namespace. Each configured **instance** owns its native account and runner-local credential reference; explicit **bindings** connect native conversations to residents, enabling independent bots, multiple accounts per resident, or deliberate account sharing.
- **Single correspondence authority:** The daemon's correspondence journal owns accepted intake, checkpoints, dispatch claims, and service outcomes; run journals own presentation. External connectors never maintain a competing inbox database or depend on opt-in diagnostics.
- **Why a portable Rust runner & public addon protocol:** Keeping provider protocol, WebSocket/Gateway lifecycles, rate limits, and credentials in a separate runner process (`boxen discord-connector` or external addons in any language) keeps SDK dependencies and credentials out of resident tool loops while preserving one correspondence authority.
- **Local runner scoping:** Loopback connector runners resolve their stored instance owner through an instance- and action-allowlisted capability boundary, rejecting peer forwarding and general daemon operations without copying a controller's private machine key.
- **Self-echo exclusion:** Connectors exclude messages authored by their own configured account (including shared-account bindings) so residents do not trigger echo loops; self-only batches advance durable checkpoints without mailbox fanout or activation.
- **Operator permission vs. resident attention:** Operator grants authorize which surfaces and actions (read, reply, react, uploads, presence) an instance may use, with deny precedence and explicit `except_users` exclusions. Resident interests separately select permitted input. Watching never grants access, broad grants never implicitly watch ordinary traffic, and dispatch rechecks current policy against trusted native metadata.
- **Honest failure, splitting, and bounds:** Claimed external sends (including Unicode-safe multipart Discord splits) are never automatically replayed after lost responses or restarts. Oversized inputs become bounded availability records with explicit unretained portions rather than fabricated text or poison messages. Repeated connector errors use bounded health/counters outside resident context while isolating per-conversation failures.

## Content-addressed attachments

- **Decoupled from journals and source paths:** Original files (`src/attachments.rs`) are retained as content-addressed immutable bytes before acceptance, keeping journals small and preventing later edits or deletions of source files from mutating history.
- **Incomplete transfers stay unreadable:** Unfinished uploads are never visible to readers; retries and drafts never silently reread original source paths, and missing/damaged blobs surface a legible notice.
- **Explicit model perception:** Attachments are referenced by metadata in messages and runs rather than auto-injected into prompts; models read contents explicitly (`boxen_read` or native runtime tools).

## External Discord API constraints

Four platform constraints shaped the bundled Discord runner:

- **Message Content Intent:** Empty text/embed/attachment fields in Discord responses do not prove a human sent an empty message when content access is unavailable; Boxen preserves native field availability and labels ambiguous empty inputs explicitly ([Discord message resource](https://github.com/discord/discord-api-docs/blob/main/developers/resources/message.mdx)).
- **Gateway lifecycle:** Gateway intents, heartbeats, session resume, and invalid-resume gaps belong to the runner and correspondence checkpoints rather than resident tool loops ([Discord Gateway](https://github.com/discord/discord-api-docs/blob/main/developers/events/gateway.mdx)).
- **Per-route rate limits:** Rate limits vary by account, route, and shared buckets, so the runner honors retry headers conservatively rather than assuming fixed throughput ([Discord rate limits](https://github.com/discord/discord-api-docs/blob/main/developers/topics/rate-limits.mdx)).
- **Short `enforce_nonce` window:** Discord's nonce deduplication covers only a brief window; it complements the daemon's durable dispatch receipt but cannot justify replaying an uncertain historical send after a restart ([Create Message fields](https://github.com/discord/discord-api-docs/blob/main/developers/resources/message.mdx#create-message)).
