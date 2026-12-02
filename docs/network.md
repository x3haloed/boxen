# One network of machines

Pairing admits a machine to the user's Boxen network. Members have full operator
access to each other's agents and threads, including ones created before pairing.
Admission to one member propagates to the other reachable members. This replaces
the earlier interpretation of each pair as an isolated authorization relationship.
A daemon/data directory participates in one network; selectively sharing a host
with a guest is outside this first implementation.

## Membership and endpoints

Machine public keys remain the authenticated identities. Existing `peers/KEY.json`
records now carry membership generations, removal records and endpoint revisions.
Noise still proves possession of the corresponding private key; an endpoint or
label alone never authorizes a connection. Public keys and small address records
propagate; private keys and inference/connector credentials do not.

A running daemon remembers one numeric address per peer from a successful
outbound Noise authentication after fresh hostname resolution. This in-memory
cache holds at most 128 peers and expires five minutes after that authentication.
It is consulted only when hostname resolution fails or returns no addresses.
Successful resolution always takes precedence, including when its returned
addresses are unreachable. A cached connection still verifies the selected
peer's key before sending an application request; an authentication failure
discards that candidate. Exact endpoint text, membership generation and endpoint
revision bind each entry, so changed endpoints, removal and re-admission cannot
reuse an earlier binding. A successful fallback does not extend expiry.

The cache neither changes the advertised hostname nor persists a second address
store. Restarting the daemon clears it; separate one-shot CLI processes do not
share it. DNS recovery can replace the cached numeric address after a new
authenticated connection. No request is resent after an uncertain send or reply.
Opt-in diagnostics report `connect.resolve_failed`,
`connect.cached_address_selected`, `connect.address_cache_miss` and
`connect.cached_authentication_failed` (or `connect.cached_binding_changed` for
a concurrent membership update); `connect.authenticated` identifies the
resolution source and numeric address. Cache behavior is independent of logging.

Rust transport tests combine controlled resolver failures with real TCP and
Noise exchanges. They cover expiry, fresh-resolution precedence, peer identity
pinning, cold state, changed/revoked membership, and endpoint changes during
resolution or authentication without application dispatch. The three-daemon
network smoke test also checks cache population through an authenticated HTTP
hostname request and its structured diagnostic outcome.

Initial admission still uses reciprocal `trust` through an already authenticated
bootstrap channel. The optional address makes the peer available to background
synchronization without opening a GUI first:

```sh
boxen trust OTHER_PUBLIC_KEY "Other machine" --address example-host:42424
boxen serve --listen 0.0.0.0:42424 --advertise example-host:42424 --name "Workstation"
```

A successful direct connection also remembers a previously unknown endpoint.
Membership exchange learns the sender's reachable IP/listen port when needed.
`--advertise` supplies an explicit LAN endpoint; a subsequent explicit `trust
--address` updates a member's endpoint. Local desktop address fields remain
compatible bootstrap inputs. Reachability, identity and membership are distinct.
All participating daemons need this network-capable version; an older paired
implementation does not gain network-wide authorization or mail transport.

One background worker per daemon exchanges bounded snapshots over the existing
Noise transport. It sleeps between passes and backs off unavailable peers, with
coalesced diagnostic failure counts. It does not maintain a persistent connection
to every member, copy workload journals or require an always-on coordinator.
Limits are 128 retained membership records (including removals), 4096 resident
address entries per host, and 1 MiB per cached host directory. Only a directly
authenticated host publishes that host's resident directory. A cached location
continues to support outgoing queue acceptance while its host is unreachable.
Traffic uses direct source-to-destination connections; membership introductions
do not relay workload traffic or bypass host firewalls.
An unknown or ambiguously advertised resident location rejects acceptance rather
than inventing a route. Resident relocation remains outside this slice.

Members are equally trusted administrators and can admit or remove machines.
Merging two previously separate paired groups joins their membership. Membership
is eventually consistent, not a consensus log: disconnected members learn changes
when a surviving connection becomes available. Concurrent records converge by
generation, removal precedence, endpoint revision and deterministic tie-breaking.
An endpoint update alone is not a new admission. A damaged member record stays unavailable and preserved without denying unrelated healthy peers; network status and transition diagnostics expose the issue.

`boxen untrust KEY` now records a network removal rather than deleting a local
allowlist file. The removal propagates and survives restart; stale snapshots do
not undo it. Connections and retained-event watches recheck current membership.
An unreachable machine cannot learn revocation instantaneously, and removing a
member does not stop its already accepted workloads or erase its local records.
Explicit reciprocal pairing readmits an identity with a newer admission generation;
ordinary restart and endpoint refresh do not. A removed installation that learned
its own removal needs explicit local pairing as well as a current member's
readmission. A partitioned group with no connection to current members cannot
receive membership updates.

## Operator access and provenance

The authenticated machine-operator boundary aggregates host-local catalogs and
resolves existing objects to their original continuity namespace. Stored `owner`
keys remain original creation/continuity provenance; new access does not rewrite
resident IDs, mailbox addresses, native sessions or historical run ownership.
Follow-up work and activation continue in that original namespace. Revision
checks, exact-ID conflict checks and native backend pins remain unchanged.

This boundary covers discovery, history/replay, context, resident updates and
activation, thread controls, definitions, schedules, observation configuration,
connector administration and inference recovery. Agent-facing tools still act as
the attached resident; sharing operator access does not turn an agent's mailbox
read or send into impersonation of another resident. Local connector-instance
capabilities retain their instance/action allowlist and cannot become a general
operator or forwarding capability. Pairing remains full execution access, not
OS sandbox containment.

The existing loopback authenticated operation envelope supports:

```json
{"op":"network","args":{"action":"status"}}
{"op":"network","args":{"action":"admit","key":"PUBLIC_KEY","label":"Other machine","address":"example-host:42424"}}
{"op":"network","args":{"action":"rename","key":"PUBLIC_KEY","expected_label":"Other machine","label":"Build host"}}
{"op":"network","args":{"action":"remove","key":"PUBLIC_KEY"}}
```

A rename changes the shared display label of an active member, using the existing
membership revision to propagate it. A stale expected label rejects unless the
requested name is already current. A daemon restart retains the stored name.
An explicit `serve --name` sets the name at startup, including on restarts.

`GET /api/status` returns the local display name in `local_label` and includes member
labels and endpoints in `peers`; custom clients can discover
them independently of desktop storage. The desktop refreshes membership and uses
those endpoints for the existing machine, agent and thread projections. The
ordinary CLI also accepts `boxen request HOST:PORT PUBLIC_KEY JSON` for an
authenticated operation without a GUI.

## Durable cross-machine mail

An agent's stable resident ID is its Boxen address. The compact host directory
locates it. Human client addresses retain their explicit machine and client IDs;
joining a network does not rewrite or merge separate client addresses. The desktop
presents stable human clients (`id` equal to their machine key) together across
network hosts, while arbitrary automation client IDs remain separate. Operators
can query a retained client namespace with `client_inbox` and an explicit
`machine`. This explicit address also retrieves history created on a host before
a different desktop connected; the authenticated caller is not implicitly the
historical recipient.

The existing correspondence journal owns outgoing acceptance, destination mailbox
intake and delivery receipts. There is no second network inbox database. A source
accepts an immutable message and its destination route in one journal record
before acknowledging it. It retains at most 256 pending network sends. Four
workers wake on durable enqueue or a due retry, independently of membership
synchronization. Each carries one delivery at a time, including its attachment
transfers, and each destination can occupy only one worker. A failed peer
transport delays further sends to that destination until the failed message's
retry deadline. Skipped messages keep their existing receipts. The destination
delay is process-local and the attempted message's retry deadline is durable.
If four destinations occupy all workers, further destinations wait for a slot.
Unknown location, full pending storage or failed retention reports nonacceptance.

Source-side `delivery.status: queued` means **saved on the accepting machine,
awaiting destination acknowledgment**. `accepted` with `accepted_on` means the
destination retained it in the recipient's mailbox. Neither means activation,
attention, comprehension or reply. `messaging status` exposes the current receipt,
attempt count, per-message retry deadline and bounded failure cause. A live
destination delay can defer a queued message past its own deadline.
`mailbox_status` includes the
pending network count. Source outgoing copies are excluded from inbox projection.

The receiver validates the authenticated source, local recipient and exact retained
message. Repeated delivery after lost acknowledgment returns the original intake
without duplicate mailbox entries or another presentation. Changed input under
an accepted ID rejects. New inbox acceptance uses normal optional activation;
messages arriving during an activation wait for a later batch. Private narration
never becomes mail automatically. Network replies use the same explicit send path.

Exact retries retain the original route even when the directory changes. Restart
does not resubmit model work or historical tool effects. A removed destination
retains queued mail and an unavailable-route cause; it cannot receive that mail
while removal is in force. Explicit readmission can make that retained route
available again. A destination storage failure leaves the source message queued
rather than claiming delivery.

The desktop submits newly composed mail to its local daemon for durable outgoing
acceptance, so closing the GUI or losing destination connectivity does not own
execution or delivery lifetime. Its existing receipt text distinguishes queued
mail and polls accepted-message status without resending. Saved unresolved older
requests retain their exact original destination/request for explicit retry.

## Verification

`scripts/network-smoke.py` runs three actual daemons with only adjacent bootstrap
pairs, then checks indirect membership, a new direct connection, preexisting
host-local resident discovery/update, cross-namespace history replay, offline mail,
source restart, destination storage failure, conflicting retry rejection, a deliberately lost real Noise acknowledgment, exact intake and
explicit replies, resident-to-resident cross-host relay and no-reply completion. It fills the pending outbox and checks that removal prevents
dispatch without discarding accepted queued mail. It also checks retained removal and rejection of an old member.
The controlled Codex backend supplies model/tool behavior; this is not live model
evidence. The same script runs against native and actual APE artifacts and is part
of the Linux rotation. Platform checks include notification/blocking behavior and
idle CPU. Existing runtime, messaging, scheduler, context and desktop suites retain
their effects/provenance tests with shared machine-operator access expectations;
identity-scoped runtime and connector capabilities remain distinct.

## Delivery performance benchmark

`python3 scripts/mail-delivery-bench.py target/release/boxen` measures
cross-machine mail on three isolated daemons on one POSIX host. The sender
queues a backlog for an impaired destination and sends at a fixed rate to a
healthy destination through recovery. The impaired link closes TCP connections
by default. `--fault stalled` holds the connection open without forwarding it
until recovery. The two daemon peers still perform Noise authentication.
`--fault attachment-stalled` retains the first attachment chunk and stalls
the next write. The test checks that the attachment-bearing message waits for
the retained original and verifies the exact delivered bytes after recovery.
`--fault healthy` provides a comparison with both links healthy. Use
`--outage 14 --require-timeout` on a stall case to require evidence that a
mail attempt reached the transport timeout before recovery. The same command
accepts the portable `.com` artifact.

The benchmark checks exact inbox membership and measures durable source
acceptance, durable destination acceptance, and the retained sender receipt
from filtered diagnostic events on the same clock. It reports the healthy
delivery p95, impaired backlog drain time, attempts, source CPU, sampled peak
resident memory, and individual timings. It runs without model credentials or installed
services. Run one trial at a time and alternate baseline and candidate binaries
under the same fault schedule. The regular network smoke test covers restart,
storage errors, and acknowledgment loss separately.
