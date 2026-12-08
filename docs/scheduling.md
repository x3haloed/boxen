# Scheduling and heartbeats

Boxen provides one host-local scheduler (`src/scheduler.rs`) for one-time future events and recurring jobs—supporting both resident activations and ordinary anonymous thread requests.

## Core invariants

- **Heartbeats are an ordinary usage pattern:** A heartbeat is simply a recurring scheduled job carrying saved directions with its definition—not a separate heartbeat subsystem.
- **Communication contracts stay intact:** Scheduled resident jobs trigger resident activations under mailbox rules (private narration stays private unless explicitly sent); scheduled anonymous thread jobs run ordinary request/response turns. Provenance records trigger identity separately from saved directions, injected cleanly across built-in and managed runtimes without replacing native developer instructions.
- **Daemon-owned lifetime & shared-network visibility:** Scheduled jobs survive client disconnects and daemon restarts. Admitted network operators can inspect and manage schedules across paired hosts (stored `owner` remains provenance), while residents can only schedule within their own scope.
- **Coalescing and busy deferral without catch-up storms:** Schedules use absolute Unix timestamps and anchored fixed intervals rather than wall-clock cron SLAs. An overdue one-time job fires once; missed recurring ticks coalesce into a single next fire; busy targets or saturated execution slots defer firing without spawning overlapping runs on the same conversation. Coalescing protects against bursts and is distinct from a usage or spend budget.
- **Immutable targets & non-destructive edits:** Job updates use revision checks; targets are immutable once created; pausing, editing, or deleting a schedule never cancels runs already accepted.
- **Separate timing and execution authorities:** The timing journal owns when jobs are due and hands off deterministic claims to the run journal (`dispatched` ≠ `completed`). After restart, recovered claims reconcile against accepted runs without replaying potentially completed effects or gating future work on acknowledgment.
- **Internal timers vs. workload targets:** Observation delivery and source polling use typed internal timers separated from user-facing workload targets; ended or expired internal delivery timers are retired rather than ticking indefinitely.
- **Storage-failure isolation:** A damaged or unavailable schedule store is isolated and reported rather than taking residents or ordinary workloads offline.
- **Still planned:** Cross-host schedule ownership/migration, calendar/timezone recurrence rules, and spend/usage budgets.
