# Contracts

Language-neutral definitions shared between services. No service owns this folder, and it holds no
domain logic. See [`docs/architecture.md`](../docs/architecture.md) §11.

| Folder | Holds | Status |
|---|---|---|
| [`bus/`](bus/) | the bus member protocol (`bus.proto`) | draft, not implemented |
| [`encoding/`](encoding/) | the canonical encoding for hashing (`c1`) and its conformance vectors | decided, no vectors yet |
| [`events/`](events/) | the event catalog: every integration event | empty |
| [`facts/`](facts/) | fact schemas | format open |
| [`vectors/`](vectors/) | golden vectors for book computation | provisional format |

Changes are additive: new optional fields, new event types for breaking changes, and new enum values
one release before writers emit them (`docs/architecture.md` §4.1).
