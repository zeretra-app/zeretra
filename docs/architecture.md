# Architecture

> Status: **draft for review** (2026-12-11). Captures the system architecture as settled in discussion. The cost-basis engine's own model is in [`cost-basis-model.md`](cost-basis-model.md). Items marked **Open** or **Deferred** aren't decided.

## 1. Overview

```
              clients (web-app, ...)
                      │
              ┌───────▼────────┐        ┌──────────────────────────┐
              │  API gateway   │──────▶ │ auth provider            │
              │  routing       │        │ (in-house or external)   │
              └───────┬────────┘        └──────────────────────────┘
                      │ forwards the token
        ┌─────────────┼─────────────┐
    ┌───▼───┐     ┌───▼────┐        │            public APIs (backend/<service>/api/)
    │ledger │     │ ingest │       ...
    └───┬───┘     └───┬────┘
        │             │                          member protocol (gRPC)
   ═════╪═════════════╪══════════════╪═════════  bus hub ──▶ backbone (deferred)
        │             │              │
                ┌─────▼──────┐  ┌────▼───┐
                │ cost-basis │  │ oracle │      internal: no public API, events only
                └────────────┘  └────────┘
```

| Service | Responsibility |
|---|---|
| **ledger** | system of record for facts, elections, checkpoints and period closes. Owns books and recomputation jobs. Serves results |
| **ingest** | exchange and wallet adapters, raw source data, reconciliation, matchers (transfer links, Smart Spec ID). Proposes facts |
| **cost-basis** | the stateless engine. Computes a book from its input and announces the result |
| **oracle** | price observations (later) |
| **bus** | the hub: the member protocol, plus the backbone behind it |

**Open:** who owns pushing updates to clients (SSE or WebSocket through the gateway: `ledger`, or a small notifier service), and whether an `identity` service exists at all (§2).

## 2. Authentication and authorization

- **The gateway** asks the auth provider to validate (or exchange) the client's token, then forwards it. The provider can be in-house or an external identity provider. **The gateway holds no authorization logic.**
- **Each service verifies the token itself** (for JWTs, a local signature check against the provider's public keys), so it doesn't depend on the gateway having done its job, and a request that bypasses the gateway is still rejected.
- **Each service decides what the token allows:** ownership of the requested resources, scopes, roles.
- **With an external identity provider,** users and credentials live there. An `identity` service only exists if the product's own user data (profile, settings) grows enough to need one.
- **Account deletion** also deletes the user at the identity provider (see `cost-basis-model.md` §2.3).

## 3. Communication between services

- **Services talk only over the bus.** There are no synchronous calls between services.
- **cost-basis is reachable only through events.** No synchronous endpoint, so nothing can come to depend on it, even implicitly. Interactive cases (a what-if with another method, a small preview) also go through events and a notification. A direct call can be added later only as an explicit decision.
- **The bus isn't the system of record.** Facts live in `ledger`'s storage. Events are notifications.

## 4. Internal and external events

| | Internal events | External (integration) events |
|---|---|---|
| Scope | inside one service, between its own modules | between services, through the hub |
| Implementation | **the service's own choice:** in-process, a table in its database, or nothing | the member protocol (§5) |
| Contract | private. Can change freely | public, in `contracts/events/`, versioned |
| Latency | none: consumed directly | one hop through the hub |

**Rules:**
- **A service consumes its own internal events directly** and never routes its internal flow through the hub.
- **Internal events never leak.** No other service subscribes to them, and they never appear on the hub. Whatever another service needs becomes an explicit integration event.
- **Translation at the boundary is explicit:** a small, reviewed mapping from internal to integration events. It's also where personal data is stripped or turned into references.
- **Internal storage still follows the data rules:** partitioned by user, with a retention limit, and covered by erasure (`cost-basis-model.md` D12, D16, §2.3).

### 4.1 Integration event contracts

Each event type is described in an **event catalog** in `contracts/events/`:

| Field | Meaning |
|---|---|
| name with its major version | e.g. `book.computed.v1`. A breaking change, or a change of meaning, is a **new type**, published alongside the old one for as long as consumers need it |
| version | semver of the schema. A minor version adds optional fields; a patch only clarifies |
| **owner** | the **one** service that publishes it. The folder is neutral, but every event has a single owner |
| **key kind** | which entity's ID the event is keyed by (e.g. book, user, account), from a fixed list. An event keyed any other way is refused |
| meaning | what the event states |
| schema | the payload, as a Protobuf message |

**Payloads are Protobuf,** like the bus protocol, so the bus has one schema language. Proto3 enums are open (unknown values are preserved), which suits the open-enum rule below. Additive evolution maps onto new field numbers, and removed fields are `reserved`. **Facts aren't event payloads:** they travel by claim-check and keep their own canonical encoding for hashing (`cost-basis-model.md` D3). Golden vectors stay JSON, for readability.

**Evolution rules:**
- Consumers ignore fields they don't know.
- **Open enums:** every enum records the release each value arrived in. Readers learn a value one release before writers may emit it, so a consumer one release behind never meets an unknown value.
- **Payloads are IDs and references, not personal data** (`cost-basis-model.md` D14). Large inputs and outputs travel by **claim-check**: the event carries a reference to stored data, never the data itself.
- **Event IDs are deterministic,** derived from what the event describes (source IDs, fact IDs, input hashes), never random. This is what makes reliable publishing possible without a shared outbox (§6).

## 5. The bus hub and member protocol

The hub is a **generic bus**: every service is a **member** and connects over a language-neutral protocol, defined in **gRPC** (`contracts/bus/bus.proto`). The protocol is specified by its **semantics** (join, lease, ack, fail, publish, credits), and the transport carries them.

```proto
service Bus {
  rpc Join(JoinRequest)          returns (JoinResponse);       // unary
  rpc Publish(PublishRequest)    returns (PublishResponse);    // unary, idempotent by event ID
  rpc Deliver(stream FromMember) returns (stream ToMember);    // bidirectional, one stream per group
}
// ToMember:   Delivery { lease, group, attempt, event }
// FromMember: Open { group, credits } | Ack { lease } | Fail { lease, error } | Credit { n }
```

**Why the stream is split this way:**
- **Join and publish are unary calls,** so each gets its own response and error. Carrying them on the stream would mean rebuilding request/response inside it (correlation IDs, per-message errors).
- **The stream carries only deliveries down, and acks, fails and credits up.**
- **One stream per group,** so a slow handler in one group can't hold up another.
- **Credits limit unacked deliveries.** HTTP/2 flow control counts bytes, not messages, so the member grants credits explicitly (the window).

**Joining:**
- An operator command issues a one-time join token. The member exchanges it for its own secret, sent on every call afterwards.
- A member declares the event types it **owns** and the consumer **groups** it reads. The hub refuses a type another member owns, a type nobody publishes, and a group name already taken.
- The hub is served **only on an internal listener**, never through the gateway.

**Publishing:**
- Idempotent by event ID. A retry can't create a duplicate.
- A batch keeps its order.
- The hub checks every event against the catalog: **the schema, the owner, and the key.** A batch with any invalid event is rejected whole.

**Delivery:**
- At least once, to **durable consumer groups** (each group gets every matching event from the moment it was registered). The hub fans each event out to every matching group.
- A delivery stays **leased** until it's acked or failed, or the stream drops. A dropped stream means redelivery, and the old lease is refused.
- **Per-key order within a group:** a key's next event waits until the previous one is acked, while other keys go ahead. Zeretra's **money correctness never relies on this order**: the engine owns the order of facts, results are checked by input hash, and handlers are safe to repeat. That keeps any future backbone possible.
- Retries with backoff, then a **dead letter**, visible to operators.
- At most as many unacked deliveries per stream as the member has granted credits.
- A **stream error** returns every lease on that stream to the queue (redelivery is fine, since handlers are safe to repeat). Handler errors are per-message `Fail` frames, never stream errors.

**Running the hub:**
- At least two instances. State (groups, deliveries, leases) lives in the backbone, not in hub memory, so instances are interchangeable.
- **Long-lived streams stay pinned to one instance,** so the server sets a maximum connection age and members reconnect with backoff. New instances then receive members, and moving is safe because leases live in the backbone.
- **Keepalive pings on both sides,** so idle timeouts in proxies or load balancers don't kill quiet streams. HTTP/2 end to end on the internal network.
- **Observability per message, not per call:** custom metrics, and trace context in each delivery. A stream is one gRPC call carrying many messages, so standard per-call metrics say little.
- **Debugging:** `grpcurl` with server reflection, plus hub-side logging.

### 5.1 Adapters: monolith and detached modes

```
service code ──▶ Bus interface (SDK): publish(events), subscribe(group, handler)
                     │
          ┌──────────┴───────────┐
   in-process adapter       gRPC adapter
   (monolith: the hub in    (detached: the hub in
    the same binary)         another process)
```

- **Service code sees only the `Bus` interface.** Whether the hub is in-process or remote is chosen at startup, by configuration.
- **The in-process adapter skips only the network, not the hub.** It still goes through the hub's logic: validation (schema, owner, key), durable groups, leases, the backbone. Monolith mode therefore never brings back a database shared between services and the hub.
- **Both adapters pass the same conformance suite,** written against the `Bus` interface's semantics: at least once, per-key order, leases, redelivery, credits, dead letters. Otherwise monolith and detached behaviour would drift, and bugs would only show up after splitting.
- **The in-process adapter exists only in the hub's language.** If the hub is in Go, Go services can share its process. **cost-basis (Rust) is always detached,** through gRPC.
- **Deferred:** the hub's internals and its backbone. Postgres is the likely first backbone, as in flagwise, where fan-out to durable groups, per-key head-of-line leasing, single-writer locks and wake-on-commit are implemented in SQL. **Every Postgres-specific feature stays inside the hub.** No member shares a database with the hub or with another member. Change data capture isn't needed: members don't share an outbox with the hub.

## 6. Publishing reliably

Changing a service's state and publishing an event can't happen in one transaction across the service and the hub (the **dual-write** problem). Zeretra avoids a separate outbox in almost every service with three patterns:

| Pattern | How it works | Used by |
|---|---|---|
| **1. Publish, then commit, with deterministic IDs** | after a crash, the service redoes the work from its last durable position, produces the same events with the same IDs, and the hub drops the duplicates | **ingest** (fact IDs from source IDs; the sync cursor advances only after a successful publish), **oracle** (IDs from asset, quote, time and source) |
| **2. The state table as the log** | append-only state already is an ordered log. A publisher sends rows past the last published position, then advances the position | **ledger** (the facts table; results stored with versions) |
| **3. Ack only after publishing** | a stateless consumer publishes its result, then acks. A crash before the ack means redelivery and a repeat | **cost-basis** |

A service needs an outbox (which is then simply its internal bus, §4) **only when its events can't be re-derived** from its own durable state. That's a case to justify, not the default.

## 7. The cost-basis flow

```
ledger:      stores the input bundle (checkpoint + facts after it) → publishes BookInputReady { book, input_ref, input_hash }
cost-basis:  reads the bundle → computes → stores the output → publishes BookComputed { book, input_hash, output_ref } → acks
ledger:      accepts the result only if input_hash is still the book's latest → BookUpdated
```

- **ledger doesn't know who computes,** and cost-basis doesn't know who asked. Several subscribers can react (a shadow engine for comparison tests, for instance) without either side changing.
- **Input and output pass by reference** (claim-check), so the engine stays stateless: it reads one input and writes one output.
- **Repeats are safe:** the engine is a pure function, and ledger ignores a result it already has.
- **Stale results are discarded:** if new facts arrived while the compute ran, the result's `input_hash` no longer matches, and the next coalesced job covers it.

## 8. No coupling between services

Services that work together always share something. The rule is that **the only thing they share is a published, versioned contract.**

| Coupling | Rule |
|---|---|
| **Code** | no imports across services. Only `contracts/` and the `sdk/` |
| **Data** | each service owns its storage. Data reaches another service only through events, or by claim-check reference |
| **Time** | asynchronous only: a producer never needs a consumer to be running |
| **Location** | services find each other only through event types on the bus. No addresses |
| **Deployment** | contracts change additively; consumers ignore unknown fields; producers keep the previous version during a transition. Every service deploys independently |
| **Knowledge** | events ("this happened") by default. A command ("you, do this") needs a stated reason |

## 9. Repository layout

```
zeretra/
├── contracts/            # language-neutral; shared between services; no single service owns it
│   ├── facts/            # fact schemas, versioning
│   ├── encoding/         # canonical encoding for hashing
│   ├── events/           # the event catalog: envelope and every integration event (Protobuf)
│   ├── bus/              # bus.proto (the member protocol) + conformance scenarios
│   └── vectors/          # golden vectors for book computation (JSON)
├── sdk/                  # per language: the Bus interface, its adapters, generated types. No domain logic
│   ├── go/               # in-process adapter + gRPC adapter
│   └── rust/             # gRPC adapter
├── backend/
│   ├── bus/              # the hub: gRPC server, in-process entry point, backbone drivers
│   ├── ledger/
│   │   └── api/          # public API, consumed by clients through the gateway
│   ├── ingest/
│   │   └── api/
│   ├── cost-basis/       # no api/: internal, events only
│   └── oracle/
├── web-app/              # generates its client from backend/*/api/
├── landing-page/
├── deploy/               # deployment config, including the gateway
├── tools/
└── docs/
```

**Rules:**
- **Services depend only on `contracts/` and `sdk/`.** Never on each other.
- **Clients depend only on `backend/*/api/`.**
- **`contracts/` and `sdk/` hold definitions and infrastructure only,** never domain logic.
- **Neutral contracts still have reviewers:** a `CODEOWNERS` entry per subfolder, and CI checks that changes are compatible (additive only, previous version still supported).
- **Every implementation passes the shared suites:** each SDK the bus conformance suite, every engine the golden vectors.
- **Folders aren't deployments.** Several services can run in one process at first, as long as they keep separate folders, storage and contracts.
- **Folders are created when work on them starts,** not in advance.

## 10. Enforcement (planned)

Rules nobody checks erode. Following flagwise:
- **An import-boundary lint:** no service imports another; `contracts/` and `sdk/` never import services.
- **A text lint** for rules that only show in the source, e.g. a service's SQL naming another service's storage.
- **Each service boots alone** on its own storage, in a test.
- **A topology test suite** proving that every service can be detached and run as its own process.

## 11. Decisions log

| # | Decision | Why | Rejected alternatives |
|---|---|---|---|
| 1 | The gateway validates with the auth provider and forwards the token; services decide authorization | only services know who owns what; no gateway logic to keep in sync | authorization in the gateway (it would need every service's ownership data) |
| 2 | Services also verify the token themselves | no implicit trust in the gateway; a request that bypasses it is still rejected | trusting the gateway |
| 3 | Services talk only over the bus | no temporal or location coupling | synchronous calls between services |
| 4 | cost-basis has no synchronous endpoint | no implicit coupling to a direct path | a direct compute endpoint for interactive cases |
| 5 | A generic bus hub with a language-neutral member protocol, every service a member | one place knows the backbone; a new language needs only a protocol client; the hub enforces schema, ownership and keys centrally | an SDK per language talking to the broker (cost grows as languages × brokers); flagwise's hybrid (core services sharing the hub's database) |
| 6 | Internal and external events | internal events change freely; only integration events are contracts | one event space for everything (every internal event becomes an unversioned contract) |
| 7 | Reliable publishing through deterministic IDs, the state table as the log, or ack-after-publish | avoids a separate outbox in almost every service | a mandatory outbox and relay in every member ("a bus on top of a bus") |
| 8 | Event catalog: one owner per type, major version in the name, key kind, open enums | neutral location without vague ownership; breaking changes become new types; enum additions can't break consumers one release behind | contracts in the publisher's folder (consumers would know the publisher); "additive only" without an enum rule |
| 9 | Per-key order guaranteed by the hub, but money correctness never relies on it | keeps any future backbone possible | requiring per-key order for correctness (few brokers offer it natively) |
| 10 | Per-service folders under `backend/`; neutral `contracts/` and `sdk/` at the root | clear ownership; services move freely; one SDK per language ecosystem | a central API/edge service; contracts owned by one service; `platform/` or `libs/` umbrellas |
| 11 | `ledger` is the system of record and owns books and jobs | cost-basis is stateless; someone must own storage and orchestration | a generic "api" service bundling unrelated jobs |
| 12 | gRPC for the member protocol: unary join and publish, a bidirectional delivery stream per group, explicit credits | acks travel on the open stream (no extra round trips); built-in flow control; excellent libraries in Go and Rust; generated types | SSE + HTTP, as in flagwise (simpler and debuggable with curl, but one request per ack); everything on one stream (rebuilds request/response inside it) |
| 13 | Protobuf for event payloads | one schema language on the bus; proto3 open enums fit the open-enum rule | JSON payloads inside Protobuf bytes (two schema languages) |
| 14 | A `Bus` interface with an in-process and a gRPC adapter, held to one conformance suite | monolith and detached modes without changing service code; the in-process adapter still goes through the hub | services calling the hub directly; an in-process path that bypasses hub validation or shares its database |

## 12. Open and deferred

1. **Deferred:** the hub's internals and backbone (Postgres first, likely).
2. **Open:** who owns pushing updates to clients (`ledger` or a notifier).
3. **Open:** whether an `identity` service is needed at all.
4. **Open:** generating one public API spec per release from the services' `api/` folders.
5. **Open (from the flagwise comparison):** each service's internal layout; shared primitives such as an injected clock; secrets and the storage of users' exchange API credentials; tenant isolation (row-level security, separate database roles); timers; health and readiness checks; test suites for the services.
