# Guest chat

Guest chat (`src/guest_chat.rs`, `src/guest_pubsub.rs`, `guest-client/`) is a bundled messaging connector that gives one invited person a direct native desktop conversation with one specific resident over Google Cloud Pub/Sub—without granting access to the host machine or the Boxen network.

## Core invariants

- **Strict 1-to-1 isolation:** Each guest chat binds one invited guest to one resident on its own dedicated channel. Inviting another guest requires a separate connector instance and channel so conversations and credentials never mix.
- **Split credential custody:** Host and guest use separate, minimally scoped Pub/Sub service-account credentials. The host's daemon bearer token, machine identity keys, and provider keys never leave the host.
- **Conversation access ≠ execution authority:** Guest chat exposes only correspondence (and explicitly sent file attachments) with the bound resident—never machine-operator APIs, shell access, other residents, or anonymous threads.
- **Single correspondence authority:** The daemon's correspondence journal owns durable acceptance and receipts before publishing to Pub/Sub; private resident narration stays private until explicitly sent through `boxen_messages`.
