# Observation streams and external adapters

Boxen separates external observation streams from correspondence and instructions so residents and threads can monitor real-world feeds, sensors, or interactive environments without unbounded context growth (`src/events.rs`, `src/scheduler.rs`, `examples/adapters/`).

## Core invariants

- **Resource containment cannot depend on agent intervention:** Subscriptions, pending buffers, health notices, and wake rates must remain strictly bounded even if an agent never notices, repairs, or unsubscribes from a broken or noisy source.
- **Four independent layers:** Collection (external adapter or authenticated publisher), bounded buffering (per-source pending store), presentation (explicit batch delivery or `boxen_observations` pull), and activation (waking vs. passive) are separate concerns.
- **Distinct provenance:** Observations carry explicit source provenance and never masquerade as human correspondence, system instructions, or resident identity notes.
- **Shared-network operator access, resident self-scope:** Admitted network operators can inspect and manage sources/subscriptions across the network (with stored `owner` preserved as provenance), while residents only subscribe or act within their own scope. Private sources can restrict visibility through explicit `audience` scoping (used for example by Discord passive reaction streams).

## Semantics: events, snapshots, and cursors

- **Ordered events vs. current-state snapshots:** `ordered` sources retain sequential changes with explicit loss notices when bounded buffers drop older entries; `latest` sources coalesce to fresh current state without pretending every intermediate update was preserved.
- **Independent consumer cursors:** Multiple subscriptions can share one source without interfering with each other's read position, while overlapping subscriptions to the same run deduplicate delivered items without conflating their cursors.
- **Safe cursor advancement:** Accepted runs retain their exact delivered observation batch in `record.json` before advancing cursors—so interruption never loses accepted provenance, and storage failures suppress repeated wakes of the same unacknowledged batch.
- **Source time vs. receipt time, presentation ≠ comprehension:** Recorded timestamps distinguish when the external world produced an event from when Boxen buffered it, and presenting a batch establishes input availability rather than agent attention or comprehension.

## Activity-scoped lifecycle and wake discipline

- **Activity scope by default:** Agent-created subscriptions default to `activity` scope with a concrete termination/expiry (`until` or bounded duration); `persistent` interests must be requested explicitly.
- **Turn completion ≠ activity end:** Finishing a single activation does not cancel an active subscription, and unrelated heartbeats do not silently renew expiry.
- **Expiry survives outages:** Stop and expiry rules are enforced by durable timestamps and generation checks across restarts and disconnects so stale callbacks cannot revive a stopped subscription. Ended or expired delivery timers are retired in the scheduler (`src/scheduler.rs`).
- **Replacement-proof wake budgets:** Waking subscriptions count conservatively against wake windows (including recently stopped subscriptions) so replacing a subscription cannot bypass aggregate wake limits, and wake throttling never disables unrelated resident mail.
- **Passive never escalates to waking:** A passive subscription's health errors never trigger an activation on their own.

## Bounded source health

- **Transitions and counters, not error floods:** Source health is tracked separately from observation payloads using bounded transition notices (failing, recovered, suspended), repeat counters, and flapping cooldowns rather than appending an error item on every failed retry.
- **Quiet ≠ broken; domain rejection ≠ transport failure:** An empty poll from a healthy feed is normal, and a rejected adapter action is distinct from a crashed or unreachable source.

## External adapters and interactive feedback

- **Keep domain logic outside the daemon:** Game loops, sensors, and third-party polling logic live in external adapter processes (`boxen-adapter-v1`) or authenticated publishers rather than being compiled into Boxen. Adapters own domain watchdogs and rules while the daemon enforces process/I/O bounds.
- **Interactive feedback at explicit boundaries:** Agents query current state or issue actions via `boxen_adapter` and pull fresh observations via `boxen_observations` across built-in and managed runtimes (Codex registers dynamic tools at session creation and does not reconstruct older sessions silently; Claude, Antigravity, and promoted Codex residents receive them through the per-run MCP bridge).
- **Still planned:** Automatic native stream-media projection, long-lived persistent adapter supervision, and cross-machine source mobility.
