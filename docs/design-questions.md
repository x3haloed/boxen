# Problems to solve

This is an inventory of genuinely unresolved design work, not a settled architecture or an implementation checklist. [Agreed decisions](decisions.md) constrain these questions.

| Area | Open questions |
| --- | --- |
| Resident mobility & placement | How are placement preferences, destination eligibility, pre-activation continuity sync, and guaranteed source stop before handoff represented for moving a canonical resident? |
| Managed-session portability | Can a managed runtime's complete native session move across hosts with opaque state and assets intact, and when must a resident stay host-pinned rather than reconstructed? See [managed-session portability](research/managed-session-portability.md). |
| Multi-conversation & branch reintegration | How do parallel conversations of one identity coordinate, how do branches return experiences to a canonical conversation, and what happens to branch history afterward? |
| Clone inheritance & live shared memory | How are optional live shared memory, revision tracking, prompt propagation, and offline conflict resolution handled across clones or multi-machine residents? |
| Credentials & delegation | Where are secrets stored, unlocked, and scoped across machines? Can remote work use a credential without copying it? How do rotation and revocation propagate? |
| Home and work segregation | How are files, memory, credentials, tools, networks, and communication separated across trust domains, and where are OS accounts or VMs required? |
| Wide-area connectivity | How do machines discover and reach each other across NAT, firewalls, changing addresses, and sleep without undermining direct-trust guarantees? |
| Cross-host scheduling & offline continuity | What scheduling authority is host-local vs. network-wide, what continues offline, and how are competing decisions reconciled after partitions? |
| Workspaces & concurrent edits | How do workers obtain repositories, uncommitted edits, packages, and local services, and how do concurrent agents share or isolate workspace changes? |
| Multimodal streams & large artifacts | How are live audio/video streams, timestamps, and generated media represented, budgeted, and negotiated across runtimes and peers? |
| Budgets & retention | How are CPU, memory, disk, inference spend, portable-file quotas, and history/attachment retention budgeted separately so background activity does not starve interactive work? |
| Fine-grained permissions & sandboxing | How are movement and model/runtime grants scoped and expired, and how should execution access evolve if optional sandboxing is introduced later? |
| Extensions & unattended upgrades | How are third-party extensions installed, trusted, isolated, and versioned? How do mixed daemon versions cooperate, and how do automatic idle-point upgrades and live UI updates behave? See [installation and upgrades](research/installation-and-upgrades.md). |
| Guest network ACLs | Beyond single-resident [guest chat](guest-chat.md), should guests ever receive bounded multi-agent or read-only observation access without full machine-operator authority? |

## Working hypotheses (not settled commitments)

- Separate agent definitions, threads, runs, triggers, and trust domains cleanly.
- Extend the external [observation adapter](events.md) boundary to broader extension kinds once versioning and upgrade rules are settled.
- Use typed content and artifact references consistently across runtime boundaries.
