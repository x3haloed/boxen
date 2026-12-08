# Working on Boxen

Public repository content uses generic roles and synthetic example configuration. Personal names, deployment identities, local paths, real hostnames/IPs/subnets, routing IDs, organization details, and host/account details belong in ignored local configuration or private operational notes, not tracked code or documentation. Public source citations retain their attribution.

Read `docs/vision.md`, `docs/decisions.md`, and the documentation relevant to the current slice. Preserve agreed beta requirements even when implementing a simpler early case. Commit and push coherent, verified slices unless the user directs otherwise.

Keep `AGENTS.md` under 20 KB and limited to cross-cutting project invariants and working rules. Put subsystem product intent ("why") in `docs/`, and leave schemas, numeric limits, CLI flags, and verification logs in code and tests.

## Public-release hygiene

- Before committing, review added and changed content for incidental disclosures: personal absolute paths, real hostnames/IPs/subnets, account names, routing IDs, deployment labels, credentials, and private operational details. Host-specific config and verification evidence belong under ignored local storage (`work/`); tracked reports retain conclusions without identifying the test environment.
- Research based on private sources needs a separate publication check; access to a repository does not establish permission to publish its details.
- Release hygiene includes generated artifacts: remap local source and dependency paths in builds and inspect distributable binaries/bundles while preserving required APE symbols (stripping alone is not proof paths are absent).
- Correct minor incidental disclosures in the current tree without automatically rewriting history; history rewrites and credential rotation are separate decisions based on sensitivity.

## Product and architecture invariants

- **Hospitable substrate:** Agents are welcome whether or not they have a job. Preserve residents, anonymous threads, and configurable conversation structures described in `docs/vision.md` and `docs/decisions.md`.
- **Self-contained portability & desktop isolation:** Keep Boxen small and self-contained; preserve the single portable APE build path alongside native builds and label platform verification gaps honestly. Keep `desktop/` an independent Rust Cargo package so GUI/GPU dependencies stay out of the portable daemon.
- **Daemon API authority & UX governance:** The daemon owns execution, discovery, replay, and control through documented authenticated APIs. Custom GUIs are first-class clients and must not depend on browser storage or the official GUI. The user primarily directs product UX—keep provisional controls simple and discuss new GUI additions with the user before implementing.
- **Execution access:** Default execution uses Full access as agreed. Movement authority and credential distribution remain separate concerns. Host-wide computer/browser approval preferences and activation-scoped MCP bridge policies do not introduce a general sandbox contrary to agreed scope.
- **Live streaming & safe observation:** Stream backend-exposed thinking summaries, messages, tool activity, output, and status as they occur. Viewer lifetime never owns execution lifetime; reconnection replays missed retained events without duplication. Observation, polling, layout changes, and restarts never overwrite drafts or automatically resubmit uncertain work.
- **Identity determines communication:** Every identity-bearing resident has a mailbox by default; receipt, activation, and explicit sending are separate operations, and assistant output is private execution narration (never auto-delivered). Identity-less ephemeral threads keep ordinary request/response via distinct thread tools. Heartbeats are recurring jobs on the ordinary scheduler, not a separate subsystem.
- **Single durable authority:** Existing run, correspondence, and timing journals—and shared daemon tools in `src/agent_tools.rs`—are the authorities across built-in and managed runtimes. Do not introduce parallel inboxes, task registries, or opt-in diagnostic dependencies.
- **Shared machine network:** Pairing admits a machine to the user's network with mutual operator access; stored `owner` keys remain continuity provenance, distinct from resident-scoped tools and connector-instance capabilities. Execution and history stay host-authoritative; never copy private machine keys or credentials automatically.
- **Built-in inference, compaction & media:** Preserve the longest unchanged provider-input prefix across exchanges and runs—keep stable instructions, tools, and retained history deterministic and ordered, placing changing run/context metadata after projected history and outside accepted conversation state. Partial provider output is observable but never accepted conversation state before completed projection. Summary-free compaction never silently falls back to a summarizer, and helper text never impersonates original history. Native media reads retain original bytes before accepting a tool-result reference, and native PDFs never silently fall back to OCR.
- **Unattended resource bounds:** Observation streams, connector health, and failure cooldowns must remain bounded without agent intervention. Agent-created subscriptions default to activity scope with concrete expiry that survives outages and reconnects.

## Recover and keep incidents legible

Prefer useful uptime with an honest record of what went wrong over aborting on uncertainty. Recover where possible, isolate damaged components, retain incident evidence, and explain recovered state to both humans and agents. Do not gate new work on receipts, verification ceremonies, or manual acknowledgment. Uncertain prior outcomes stay uncertain and are never relabeled successful or automatically replayed. If a managed backend session is unavailable, preserve the canonical Boxen conversation with explicit reconstruction limits.

## Agent-facing language describes causes and consequences

All Boxen-authored agent-facing language—injected runtime context, tool descriptions, recovery notices, validation errors, and delivery explanations—must use causal descriptions rather than imperatives. Describe what an operation does, the conditions under which it succeeds, what it returns, and the consequences of failure (e.g., "This tool sends messages; a send without a subject line is rejected" rather than "Use this tool to send a message. You must include a subject line.").

The substrate provides tools and explains mechanics; it does not prescribe personality, priorities, productivity, or obligation to reply. Preserve resident- and human-authored notes intact, and describe actual implemented behavior rather than planned features. Narrow imperative exceptions require concrete evidence that causal wording is insufficient plus documented rationale and scope.

## Daemon diagnostic logging is a maintained capability

Instrument every new or changed daemon execution path as part of completing the feature (lifecycle transitions, decisions and outcomes, network/runtime boundaries, accepted/rejected operations, errors, recovery, and state changes). Correlate records with `machine`, `peer`, `thread`, `run`, `request`, or `connection` identifiers where applicable.

- **Off by default & hot-configurable:** Enabling, disabling, redirecting, and changing filters must work on the running daemon without restart.
- **Cheap disabled path:** Use an inexpensive enabled/filter check and lazy fields; avoid formatting strings, building payloads, serializing JSON, allocating records, or doing log I/O when no enabled sink needs the event.
- **Structured & streamable:** Emit structured records (stable event names, severity, target, timestamps, correlation fields—variable values in fields, not prose) to both authenticated remote shell subscriptions and daemon-side file sinks, with producer-side filtering.
- **Non-blocking & non-recursive:** Never block workloads behind slow or disconnected consumers. Bound buffering and expose drops through structured loss notices and counters. Instrument logging transport carefully to prevent recursive self-logging, and never re-enter logger synchronization or serialization (remove failed sinks before reporting their errors).
- **Secret hygiene & authority separation:** Never log private machine keys, auth capabilities, authorization headers, or credentials; redact recognized secret fields and keep content-rich payloads opt-in. Opt-in diagnostics never replace or weaken durable workload journals.

## Test suite discipline and verification

- **Verify real behavior honestly:** Distinguish controlled backend fixtures from actual model/runtime/UI evidence, and never treat HTTP acceptance, catalog declaration, or keyword presence as proof of model perception or comprehension. Exercise real daemon/transport paths when claiming remote behavior works.
- **Test production invariants:** Test live production code on real invariants, boundaries, recovery, and tricky logic—not `#[cfg(test)]` clones, third-party crate internals, derived serde round-trips, cosmetic checks, or literal/match-arm mirrors. Retire or retarget old tests in the same slice when replacing a subsystem or UI path.
- **Fast, deterministic unit tests:** Keep `cargo test` fast and deterministic; avoid wall-clock sleeps or slow subprocesses when a boundary test or smoke script covers them, and set `autotests = false` on crates whose `tests/*.rs` are standalone fixture binaries.
- **Smoke script hygiene:** Reuse `scripts/smoke_helpers.py` (`DaemonCluster`, `fake_codex`, `process_cpu`, `until`). Pass only runtime flags a script uses, and explicitly disable auto-discovery (`--claude ''`, `--antigravity ''`) when asserting a runtime is unavailable. Avoid redundant smoke runtime: do not rerun another smoke script's body for setup, batch independent post-restart checks behind one restart, and expose bounded overrides for multi-minute timeouts/cooldowns.
- **Portability & Linux testing rotation:** When changing concurrency, timers, or portability dependencies, run `platform-check` and `scripts/platform-smoke.py` on both native and actual APE binaries and verify blocking timeouts, notification wakeups, and idle CPU. After daemon/runtime, transport, or packaging changes, run `python3 scripts/test-linux.py` (host configured locally via `BOXEN_TEST_LINUX_HOST` or CLI arg; same APE bytes, direct LAN peer check with no tunnel fallback, `--features ape,inference-probe` for the probe suite, logs kept under ignored `work/linux/`). Keep `scripts/test-linux.py` `SUITES` and its tar bundle synchronized when adding daemon smoke scripts, fixtures, or addons.
