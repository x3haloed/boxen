# Shared machine network and LAN transport

Pairing admits a machine into one user's trusted Boxen network (`src/network.rs`, `src/protocol.rs`, `src/peer_addresses.rs`, `src/operator.rs`). Code is authoritative for wire framing, bounds, and CLI/API operations; this document captures the trust, membership, and cross-host delivery invariants.

## Direct trust and transport boundaries

- **Public-key pinning over direct LAN:** Peers authenticate mutually via Noise with pinned machine public keys. Public keys establish identity—labels and IP/DNS addresses never do.
- **No hidden relay or coordinator:** Peer traffic travels directly between machines over LAN TCP without a silent relay, NAT-traversal service, or central coordinator.
- **Loopback control isolation:** Local HTTP control binds strictly to loopback with a private bearer token (kept out of URLs, logs, and query strings). Local state stays plaintext on disk under OS user permissions; network encryption protects transit, not a compromised host.
- **Portable executable honesty:** The Cosmopolitan APE build targets one identical binary across macOS ARM64 and Linux x86-64; native builds (`boxen.exe`, native macOS/Linux) build from the same source, and platform gaps (such as Windows APE daemon startup) remain explicitly labeled.

## Single-network membership and authority

- **Full mutual machine-operator access:** Admitted network members share operator access to existing threads, residents, definitions, schedules, observation sources, and runs across the network. Stored `owner` keys remain continuity provenance—not an access barrier between your own paired machines.
- **Separate boundaries stay separate:** Authenticated machine-operator access is distinct from resident-scoped tools, loopback connector-instance capabilities, and single-resident [guest chat](guest-chat.md). No network-wide guest ACL layer is implied.
- **Identity, membership, and reachability are distinct:** A peer's public key, its membership generation in the network, and its current endpoint address are tracked independently. Private keys and provider credentials never propagate.
- **Eventual convergence with removal precedence:** Membership and endpoint directories converge through bounded anti-entropy. Removals retain generation tombstones so a removed machine cannot be silently readmitted by stale gossip, while honestly acknowledging partition and revocation limits while a host is unreachable.
- **Safe DNS fallback:** Transient DNS resolution failures may fall back to a short-lived in-memory cached IP only when strictly bound to the exact peer public key, endpoint, membership generation, and revision—never replacing Noise key verification or bypassing explicit endpoint updates.

## Host-authoritative cross-host mail

- **Execution and history stay on the executing host:** Membership and directory metadata synchronize across peers without replicating every host's full run or correspondence journals.
- **Durable cross-host delivery:** Cross-host mail routes by stable agent address through the existing correspondence journal on both source and destination. Source queued acceptance is distinct from destination mailbox acceptance, and neither implies comprehension.
- **Idempotent intake & no duplicates:** Outgoing copies never appear as incoming mail, and exact intake retries after lost acknowledgments never duplicate mailbox entries or resident activations. Unreachable destinations remain durably queued and visibly reported without silent discard.
- **Non-disruptive refreshes:** Membership refreshes, endpoint probes, and delivery-status polling never overwrite GUI drafts or resubmit pending work.
