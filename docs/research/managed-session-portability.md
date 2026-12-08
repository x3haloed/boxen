# Managed-session portability: unresolved fidelity, not assumed impossibility

Native cross-host session movement remains **unverified for Boxen**. It is a separate capability from transporting Boxen's observed history or reconstructing context in a fresh backend session. A single canonical Boxen conversation does not establish that a managed runtime's opaque native session can move intact.

Current evidence does not justify declaring Codex-, Claude-, or Antigravity-backed residents categorically nonportable, nor does it justify claiming lossless native migration. Faithful native-session migration must remain an explicit, versioned capability with a host-pinned fallback—reconstructed context must never silently substitute for a promise of exact native continuity.

## Current Boxen baseline

- **Anonymous thread movement (`src/thread_move.rs`):** Cross-host movement for anonymous threads is implemented using **conversation reconstruction** (Case 2 below) across Codex, Claude Code, and Antigravity, with reconstruction limits preserved explicitly and without replaying historical effects.
- **Resident mobility & native transfer:** Resident cross-host moves remain rejected, and **native-session transfer** (Case 1 below) remains unimplemented and unverified across all managed runtimes.

## Upstream runtime constraints

- **Claude Code:** Official documentation describes cross-host resume via an external session store or transferred transcript files, where keys depend on working directory and subagent restoration requires subkeys ([cross-host resume](https://code.claude.com/docs/en/agent-sdk/sessions#resume-across-hosts), [external session storage](https://code.claude.com/docs/en/agent-sdk/session-storage)). Boxen integrates Claude Code locally (`src/claude.rs`, `src/claude_history.rs`), but cross-host session transfer has not been exercised or verified against a pinned CLI version; exported text is not automatically a complete native transcript.
- **Codex:** Upstream app-server exposes disk/thread-ID resume plus `thread/resume.history` and `thread/resume.path`, both marked unstable (`history` specifically warned as Codex Cloud-only) ([pinned resume parameters](https://github.com/openai/codex/blob/67f0994b532b8740f14b5b738af7b7b2a915b1d6/codex-rs/app-server-protocol/src/protocol/v2/thread.rs#L340)). Existing threads also enforce provider admission matching the destination's configured provider ([pinned provider admission docs](https://github.com/openai/codex/blob/67f0994b532b8740f14b5b738af7b7b2a915b1d6/codex-rs/app-server/README.md#L322)). Observed app-server events cannot be assumed to capture opaque reasoning, compaction, sidecar, or attachment state.
- **Antigravity ACP:** Local session resume works on the executing host (`src/antigravity.rs`), while cross-host native session export/import remains unverified.

## Three distinct capability levels

Placement and recovery must keep these three cases separate:

- **Native-session transfer:** Retained native conversation/context state resumes on the destination through a tested backend mechanism. Live processes, shell jobs, sockets, and unrelated host files remain outside this claim.
- **Conversation reconstruction:** The same Boxen conversation continues with identity/memory and retained history in a fresh native session, with reconstruction limits explicitly disclosed.
- **Pinned execution:** Required native continuity cannot transfer under the selected runtime/provider configuration; remote observation and portable history continue to work while execution remains on an eligible host.

Do not automatically substitute reconstruction or switch runtimes when a resident requires native-session transfer. The beta requirement for transportable conversation history stays in place regardless of native-runtime limits.

## Two-host verification gate required before claiming native transfer

A credible proof must create a disposable native session, retain its complete migration artifacts, stop source execution, and resume on a second host with independent credentials and matching runtime/provider config, verifying:

1. Prior user/assistant turns, completed tool calls/results, identity/tool definitions, and compaction state continue as supported by the native format.
2. Required attachment bytes and sidecars arrive; host-specific paths remap or fail legibly without assuming transcript copy implies filesystem copy.
3. No tools rerun merely because a session moved; active/unknown effects remain recorded rather than retried.
4. Resume actually generates a new turn on the destination beyond displaying imported history.
5. The source host cannot continue that canonical conversation under Boxen's execution authority.
6. Missing assets, expired handles, changed directories, incompatible versions/providers, or unavailable source state produce an explicit capability failure or permitted recovery path.
