# Managed-session portability

Boxen distinguishes native-session transfer from conversation reconstruction. A canonical Boxen conversation can continue even when a different managed runtime session must be created.

## Current Boxen behavior

- **Claude Code anonymous threads:** A move stages the native transcript, its recorded launch lineage, and session-scoped custom titles, subagent transcripts, and tool-result files over the authenticated move alongside the Boxen journals. The destination checks content digests and opens the session with its own configured Claude Code before the source hands over execution authority. The native transcript bytes are preserved, and the writable copy uses the destination project's working-directory key. Missing or conflicting session data prevents the handoff. Unknown top-level entries in a session directory are skipped with a diagnostic. Symlinks and paths outside the supported session files are refused.
- **Codex and Antigravity anonymous threads:** Movement still uses conversation reconstruction with explicit limits and no replay of historical effects.
- **Residents:** Cross-host moves remain unavailable. An anonymous thread can move before being promoted on its destination.

## Upstream runtime constraints

- **Claude Code:** Official documentation describes cross-host resume via an external session store or transferred transcript files, where keys depend on working directory and subagent restoration requires subkeys ([cross-host resume](https://code.claude.com/docs/en/agent-sdk/sessions#resume-across-hosts), [external session storage](https://code.claude.com/docs/en/agent-sdk/session-storage)). Boxen moves native Claude Code files (`src/claude_history.rs`, `src/thread_move.rs`) and retains them separately from the writable destination session. Conversation transfer excludes credentials, global settings, other project sessions, and arbitrary workspace files.
- **Codex:** Upstream app-server exposes disk/thread-ID resume plus `thread/resume.history` and `thread/resume.path`, both marked unstable (`history` specifically warned as Codex Cloud-only) ([pinned resume parameters](https://github.com/openai/codex/blob/67f0994b532b8740f14b5b738af7b7b2a915b1d6/codex-rs/app-server-protocol/src/protocol/v2/thread.rs#L340)). Existing threads also enforce provider admission matching the destination's configured provider ([pinned provider admission docs](https://github.com/openai/codex/blob/67f0994b532b8740f14b5b738af7b7b2a915b1d6/codex-rs/app-server/README.md#L322)). Observed app-server events cannot be assumed to capture opaque reasoning, compaction, sidecar, or attachment state.
- **Antigravity ACP:** Local session resume works on the executing host (`src/antigravity.rs`), while cross-host native session export/import remains unverified.

## Three distinct capability levels

Placement and recovery must keep these three cases separate:

- **Native-session transfer:** Retained native conversation/context state resumes on the destination through a tested backend mechanism. Live processes, shell jobs, sockets, and unrelated host files remain outside this claim.
- **Conversation reconstruction:** The same Boxen conversation continues with identity/memory and retained history in a fresh native session, with reconstruction limits explicitly disclosed.
- **Pinned execution:** Required native continuity cannot transfer under the selected runtime/provider configuration; remote observation and portable history continue to work while execution remains on an eligible host.

Do not automatically substitute reconstruction or switch runtimes when a resident requires native-session transfer. The beta requirement for transportable conversation history stays in place regardless of native-runtime limits.

## Two-host verification for native transfer

A credible proof must create a disposable native session, retain its complete migration artifacts, stop source execution, and resume on a second host with independent credentials and matching runtime/provider config, verifying:

1. Prior user/assistant turns, completed tool calls/results, identity/tool definitions, and compaction state continue as supported by the native format.
2. Required attachment bytes and sidecars arrive; host-specific paths remap or fail legibly without assuming transcript copy implies filesystem copy.
3. No tools rerun merely because a session moved; active/unknown effects remain recorded rather than retried.
4. Resume actually generates a new turn on the destination beyond displaying imported history.
5. The source host cannot continue that canonical conversation under Boxen's execution authority.
6. Missing assets, expired handles, changed directories, incompatible versions/providers, or unavailable source state produce an explicit capability failure or permitted recovery path.
