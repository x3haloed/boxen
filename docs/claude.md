# Claude Code runtime

Boxen runs the installed Claude Code CLI under the workload account. Install Claude Code and complete `claude auth login` as that account on the executing host. The official CLI owns sign-in and subscription access. Boxen discovers the executable on the daemon's PATH or in the workload account's `.local/bin`. An explicit `serve --claude /opt/example/bin/claude` or `BOXEN_CLAUDE` sets the executable. [CLI reference](https://code.claude.com/docs/en/cli-reference) · [Authentication and credential use](https://code.claude.com/docs/en/legal-and-compliance#authentication-and-credential-use)

The runtime ID is `claude` in `start --backend claude`, `resident-create --backend claude`, and authenticated submissions. The target daemon advertises the runtime through `runtime_info`. The `claude_models` operation starts the local CLI in catalog mode without inference, session persistence, or workload MCP. It projects the model IDs and labels the CLI offers and caches the successful result for up to a minute for the same execution account. Desktop New Thread and Run settings → Choose a model, and the existing browser thread and resident pickers query the selected machine. The default uses Claude Code's `default` model selection. The runtime still determines whether the account can execute a particular model.

Claude Code owns the native session. Ordinary follow-ups and resident activations resume it using the retained native session ID. A known missing session or a recorded relocation uses bounded retained Boxen history to start a replacement session. The journal records the reason and previous native binding. Hidden runtime state and omitted payloads remain unavailable. Reconstruction supplies historical tool effects as evidence without redispatching them.

The native stream feeds Boxen's run journal, including assistant and thinking updates, tool activity, and tool results. Retained attachments are available as file references. A per-run HTTP MCP connection exposes the same daemon-owned operations as the other managed runtimes. A resident can explicitly send selected replies or finish without sending. Its output remains private narration.

Native prompt completion and run settlement are separate. A tool may return a background task handle while the task is still running. The original run owns the task's terminal notification and any new prompt Claude starts in response. The active run accepts cancellation. The adapter sends native interrupt and stop requests and treats an unconfirmed stop or lost stream as interrupted execution with potentially unknown effects. A new ordinary follow-up can start after the run settles. The runtime currently advertises cancellation, native resume, and late activity. Interactive steering and operator responses to native questions are outside this interface.

The controlled protocol suite runs with `python3 scripts/claude-smoke.py` and in the portable Linux rotation. The optional live check `python3 scripts/codex-runtime-live.py target/release/boxen --claude /opt/example/bin/claude --claude-background` uses the account's plan and exercises execution, resumption, selective correspondence, no-send completion, and a background wake.

[T3 Code's Claude provider discovery](https://github.com/pingdotgg/t3code/blob/8cfd2b5211/apps/server/src/provider/ClaudeProvider.ts) · [T3 Code's Claude adapter](https://github.com/pingdotgg/t3code/blob/8cfd2b5211/apps/server/src/orchestration-v2/Adapters/ClaudeAdapterV2.ts) · [Agent SDK model and lifecycle reference](https://code.claude.com/docs/en/agent-sdk/typescript)

## Import a local Claude Code session

```sh
boxen import-claude HOST:PORT PUBLIC_KEY NATIVE_SESSION_UUID /original/workspace --id BOXEN_ID
boxen watch HOST:PORT PUBLIC_KEY BOXEN_ID --once
boxen start HOST:PORT PUBLIC_KEY /original/workspace MODEL "New request" --backend claude --thread BOXEN_ID
```

The authenticated `thread_import` operation accepts
`{"id":"BOXEN_ID","backend":"claude","backend_thread_id":"NATIVE_SESSION_UUID","cwd":"/original/workspace"}`
as its `spec`. The Boxen ID and native UUID address different authorities.
For a Desktop conversation the UI identifier can differ from the native UUID.
The daemon reads the native UUID's project JSONL from the configured workload
account's normal Claude Code store (`CLAUDE_CONFIG_DIR`, default `~/.claude`).
The current reader supports the standard path-encoded project directory and
requires the daemon to run as the workload account. The source file is limited
to 64 MiB and 100,000 records. Quiescing the source conversation gives the
strongest snapshot consistency. The file metadata check detects changes during
the read without acquiring a native writer lock.

The existing run journal retains a snapshot of user and assistant text along the
active branch, with historical event provenance and the saved title when
available. Tool payloads, thinking, attachments, compact summaries and side
branches stay in the native store. A completed import means the snapshot was
accepted. It starts no inference, creates no mailbox and executes no historical
effect. Exact ID retries return the accepted snapshot, including after restart or
loss of the source file. A second import of the same native session is rejected.

An explicit follow-up on the source host resumes the same native session after
the other client stops writing to it. If that native session is unavailable,
continuation fails and the snapshot remains readable. The imported Boxen thread
uses ordinary request/response behavior. Claude Code import is exposed through
the CLI and authenticated API. Existing clients can display the imported thread
through their ordinary catalog and event replay.

The controlled `scripts/claude-smoke.py` suite covers active-branch projection,
catalog and replay, exact retries, same-session continuation and refusal when the
native session is missing.
