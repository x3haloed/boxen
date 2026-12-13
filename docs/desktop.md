# Native desktop workspace

`desktop/` is an independent Rust Cargo package (`eframe`/`egui`) attaching to Boxen's authenticated daemon API. Keeping it in a separate workspace guarantees window-system and GPU dependencies never enter the single-file portable daemon. Code in `desktop/src/` is authoritative for layout mechanics, styling, shortcuts, and panels; this document preserves the product and architectural invariants.

## Execution authority and safety

- **Daemon owns everything durable:** Discovery, runs, replay, correspondence, attachments, tool approvals, and credentials belong to the daemon. Closing or restarting the desktop never stops execution or loses retained events, and no custom GUI depends on desktop storage.
- **Draft and submission safety:** Unsaved message drafts and unresolved exact-ID submissions survive layout changes, polling, disconnects, and restarts. Observation, status refresh, and reconnect never overwrite drafts or automatically resubmit uncertain work.
- **Read-only inspection stays passive:** Opening, closing, paging, or replaying a thread, Agents status view, or resident activity view never activates a resident, sends mail, or repeats side effects.
- **Off-render-thread networking:** All HTTP/streaming/polling work runs off the UI thread; worker updates trigger event-driven repaints so idle CPU stays near zero and unreachable peers never freeze the window.
- **Replay & generation isolation:** Views apply retained events once per `(run_id, seq)`, replace completed items cleanly, and drop stale responses from superseded viewer generations.

## Workspace, views, and product boundaries

- **Grid workspace & shared preview slot:** The desktop uses a two-row tiled Grid layout (`desktop/src/grid.rs`) with a Watchlist sidebar and one-time migration from legacy `egui_dock` saved layouts. Anonymous threads, Mail conversations, and resident activity views share a single global preview slot across the workspace: single-click previews, while double-click, drafting, or pinning promotes a pane to a pinned home.
- **Strict anonymous vs. resident separation:** Identity-bearing conversations are excluded from anonymous thread lists if any run carries a resident attachment. Resident private narration is explicitly labeled as private activity and never presented as delivered correspondence.
- **Agents & health projection:** The Agents view is a read-only projection of resident, definition, run, and `inference_health` authorities grouped by machine and definition ID (not display name). Disconnection overrides cached healthy/running status, imported history is not an activation, and a later completed activation supersedes earlier failure status.
- **Mail & human identity:** Mail projects the daemon's client mailbox (`client:MACHINE:MACHINE`, discoverable without GUI state), preserving reply provenance, selective/no-reply behavior, and explicit send actions.
- **Reasoning settings:** New conversations show reasoning beside the model in Run settings. Existing conversations expose the daemon setting in Run settings, and resident rows place it beside their execution controls. Choices follow the executing machine’s runtime catalog. Changes apply to future runs.
- **Intentional UI restraint:** Context fullness is intentionally hidden from the desktop UI. Product UX direction comes from the user—new GUI controls and surfaces require UX discussion before implementation.
