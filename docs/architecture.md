# Architecture

> Status: **draft for review** (2026-12-29). Captures the system architecture as settled in discussion. The cost-basis engine's own model is in [`cost-basis-model.md`](cost-basis-model.md). Items marked **Open** or **Deferred** aren't decided.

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
    ┌───▼───┐     ┌───▼────┐        │            public APIs (backend/<service>/contract/)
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
| **ingest** | exchange and wallet adapters, raw source data, reconciliation, matchers (transfer links, Smart Spec ID), the pricer (§7.1). Proposes facts |
| **cost-basis** | the stateless engine. Computes a book from its input and announces the result |
| **oracle** | global market price series: fetches, stores and announces them (§7.1). Knows no tenant |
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
| Contract | private. Can change freely | public, in the publisher's `contract/proto/`, versioned |
| Latency | none: consumed directly | one hop through the hub |

**Rules:**
- **A service consumes its own internal events directly** and never routes its internal flow through the hub.
- **Internal events never leak.** No other service subscribes to them, and they never appear on the hub. Whatever another service needs becomes an explicit integration event.
- **Translation at the boundary is explicit:** a small, reviewed mapping from internal to integration events. It's also where personal data is stripped or turned into references.
- **Internal storage still follows the data rules:** partitioned by tenant, with a retention limit, and covered by erasure (`cost-basis-model.md` D12, D16, §2.3).

### 4.1 Integration event contracts

Each event type is described in the **event catalog**. Each entry lives in its publisher's contract (`backend/<owner>/contract/proto/v<N>/events.proto`, §11), as the `zeretra.bus.v1.event` option on the payload's message (`bus/contract/proto/v1/catalog.proto`), and a repo-level check reads them all as one catalog. Enum values record their arrival with the `arrives` option beside it:

| Field | Meaning |
|---|---|
| name with its major version | e.g. `book.computed.v1`. A breaking change, or a change of meaning, is a **new type**, published alongside the old one for as long as consumers need it |
| version | semver of the schema. A minor version adds optional fields; a patch only clarifies |
| **owner** | the **one** service that publishes it, and in whose contract it lives |
| **key kind** | which entity's ID the event is keyed by (e.g. book, user, account, price_series), from a fixed list. An event keyed any other way is refused |
| **scope** | `tenant` or `global`. A tenant event carries its tenant; a global one (prices, §7.1) carries none. The hub refuses either the other way round |
| meaning | what the event states |
| schema | the payload, as a Protobuf message |

**Payloads are Protobuf,** like the bus protocol, so the bus has one schema language. Proto3 enums are open (unknown values are preserved), which suits the open-enum rule below. Additive evolution maps onto new field numbers, and removed fields are `reserved`. **Facts aren't event payloads:** they travel by claim-check, in JSON Schema with their own canonical encoding for hashing (`cost-basis-model.md` §3.1, §3.2). Golden vectors stay JSON, for readability.

**Evolution rules:**
- Consumers ignore fields they don't know.
- **Open enums:** every enum records the release each value arrived in. Readers learn a value one release before writers may emit it, so a consumer one release behind never meets an unknown value.
- **Every event carries its actor, and every tenant event its tenant,** in the envelope (§10). A global event's tenant is empty, never a stand-in ID.
- **Payloads are IDs and references, not personal data** (`cost-basis-model.md` D14). Large inputs and outputs travel by **claim-check**: the event carries a reference to stored data, never the data itself.
- **Event IDs are deterministic,** derived from what the event describes (source IDs, fact IDs, input hashes), never random. This is what makes reliable publishing possible without a shared outbox (§6).

## 5. The bus hub and member protocol

The hub is a **generic bus**: every service is a **member** and connects over a language-neutral protocol, defined in **gRPC** (`backend/bus/contract/proto/v1/bus.proto`). The protocol is specified by its **semantics** (join, lease, ack, fail, publish, credits), and the transport carries them.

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
| **1. Publish, then commit, with deterministic IDs** | after a crash, the service redoes the work from its last durable position, produces the same events with the same IDs, and the hub drops the duplicates | **ingest** (fact IDs from source IDs; the sync cursor advances only after a successful publish) |
| **2. The state table as the log** | append-only state already is an ordered log. A publisher sends rows past the last published position, then advances the position | **ledger** (the facts table; results stored with versions), **oracle** (the candle table: a source can answer differently on a retry, so a redone fetch wouldn't reproduce its events, §7.1) |
| **3. Ack only after publishing** | a stateless consumer publishes its result, then acks. A crash before the ack means redelivery and a repeat | **cost-basis** |

A service needs an outbox (which is then simply its internal bus, §4) **only when its events can't be re-derived** from its own durable state. That's a case to justify, not the default.

## 7. The cost-basis flow

Facts reach ledger, and books reach the engine, the same way: stored batches passed by reference.

```
ingest:      stores a batch of proposed facts (canonical JSON lines) → publishes FactsProposed { tenant, batch_ref, batch_hash, manifest }
ledger:      reads the batch → validates, deduplicates by fact ID → stores the accepted facts → publishes FactsAccepted { tenant, batch, accepted, rejected }
```

Manual entries and user decisions (`LotSelect`, `MethodElection`, `PeriodClose`, …) reach ledger through its public API instead. Either way, ledger is where facts are accepted and stored. Writers follow the release rule: ingest never proposes a fact kind version before the release after it arrives (`cost-basis-model.md` §3.3).

```
ledger:      stores the input bundle (checkpoint + facts after it) → publishes BookInputReady { book, input_ref, input_hash, manifest }
cost-basis:  checks the manifest → reads the bundle → computes → stores the output → publishes BookComputed { book, input_hash, status, output_ref? } → acks
ledger:      accepts the result only if input_hash is still the book's latest → BookUpdated
```

- **ledger doesn't know who computes,** and cost-basis doesn't know who asked. Several subscribers can react (a shadow engine for comparison tests, for instance) without either side changing.
- **Input and output pass by reference** (claim-check), so the engine stays stateless: it reads one input and writes one output.
- **Output is incremental:** a result carries what the facts after its checkpoint made: their realizations, and with the full output their part of the graph (`cost-basis-model.md` §7.4). ledger keeps each accepted result's part; appended, they're the book's whole graph, and the core's `verify` can check them.
- **"As known on a date" is its own chain** (`cost-basis-model.md` §13): a request with `known_as_of` folds only facts recorded by then, and a checkpoint made under one `known_as_of` resumes under no other. ledger keeps the book's checkpoints under none, so an as-known question is computed from zero, or from checkpoints kept for that date.
- **Repeats are safe:** the engine is a pure function, and ledger ignores a result it already has.
- **Stale results are discarded:** if new facts arrived while the compute ran, the result's `input_hash` no longer matches, and the next coalesced job covers it.
- **Version skew** (`cost-basis-model.md` §3.3): writers never emit a fact kind version before the release after it arrives, so the engine normally understands every bundle. The `manifest` lists the bundle's fact kind versions. If the engine still meets one it doesn't support (a rollback, a skipped release), it checks the manifest before reading the bundle and answers `status: unsupported_input` with **no output**. ledger then marks the book **`waiting_for_engine`**, and the user sees "calculation waiting for an update" rather than a wrong or partial result. When ledger first sees a `BookComputed` from a newer engine version, it publishes the waiting books again.
- **Deferred:** an `engine.capabilities.v1` event, letting ledger check a manifest before publishing. The static rule makes it unnecessary for now.

### 7.1 Prices: the oracle and the pricer

The engine reads a price only for the event it names (`cost-basis-model.md` §9.2, decision 68), and the oracle's prices are global, holding no tenant data (§10.3). So pricing is split in two. **The oracle** keeps global price series and knows no tenant. **The pricer,** in ingest, decides which price values which event, and proposes that as a fact.

```
oracle:  fetches closed candles from its sources → stores them, append-only → publishes PricesObserved { series, range, batch_ref, batch_hash }
ingest:  pricer, on FactsAccepted or PricesObserved → finds events that need a price → applies its rule → stores a batch → FactsProposed
ledger:  accepts the PriceObservation facts like any others
```

#### The oracle

- **Sources sit behind a `PriceSource` interface:** list a source's markets, and fetch a market's candles for an interval and a time range, in pages. A venue's public market data, an aggregator and an FX feed are each one adapter.
- **Candles, not ticks:** `{ source, market, asset, quote, interval, open_time, open, high, low, close, volume }`, at 1m, 1h or 1d. Every number is an exact decimal string, read from the source's raw text, never through floating point. A source that sends JSON numbers is read with its digits kept.
- **Only closed candles are stored.** A candle still forming changes until it closes, so the oracle fetches up to the last closed one.
- **Markets map to asset IDs per source:** a table maps a source's market symbol (`BTCUSDT`) to a global asset and quote (D5). Unmapped markets are ignored. **No implied equivalence:** USDT isn't USD, and a series is stored for the pair the source actually quotes.
- **Checked before stored:** prices positive, `low ≤ open, close ≤ high`, `open_time` aligned to the interval and inside the requested range, no repeated `open_time`. A failing page is refused whole, the series stops, and an operator is alerted. Nothing is repaired or partly stored.
- **What's fetched is configuration:** a universe of (source, market, interval) with a start date, and a cursor per series, advanced in the same transaction that stores the page. A new series backfills from its start date, then follows. **Tenants' activity never decides what's fetched,** so the oracle's requests to providers reveal nothing about anyone's trades.
- **A stored candle never changes.** If a later fetch (an overlap, a re-backfill) returns other values for a closed candle, they're stored as its next **revision**, announced, and alerted: a source rewriting its history is rare and worth seeing.
- **Candle IDs come from what they describe:** `oracle:{source}:{market}:{interval}:{open_time}:r{revision}`.
- **The candle table is the log** (§6, pattern 2). Pattern 1 doesn't fit: a source can answer differently on a retry, so redoing a fetch after a crash could publish the same event ID with other prices. The hub would drop it as a repeat, and the oracle's storage and its consumers would disagree. Storing first and publishing from the log means every published batch is what's stored.
- **`prices.observed.v1`,** owned by oracle, keyed by `price_series` (`{source}:{market}:{interval}`), and **global**: no tenant (§4.1). The payload holds the series, asset, quote, the range covered, the candle count, `batch_ref` and `batch_hash`. The batch is the candles as `c1` JSON lines, described by a JSON Schema in oracle's contract. The event ID is `oracle:prices:{series}:{first log position}-{last}`.
- **Credentials:** provider keys are service credentials (§9.7). The oracle holds no user's.

#### The mock source

- **The first `PriceSource`,** standing in for an exchange's public market data until real sources are chosen. It behaves like a generic exchange API (market symbols, pages, a forming last candle), not like any real exchange's wire format.
- **Deterministic:** the price at any time is a pure function of (seed, market, time): a base price plus hashed noise at a month's, a day's, an hour's and a minute's scale, interpolated linearly in exact integers, never driven by a clock or a generator's state. So any candle is computed directly, without replaying the minutes before it. It's bounded and moves around its base rather than drifting like a random walk: enough to test with, not a model of a market. Coarser candles are aggregated from 1m ones, so the intervals agree: the open is the first minute's, the close the last minute's, high and low the extremes, volumes summed.
- **The time is told, not read:** the mock answers as of the time a test sets. A candle not yet closed is forming: what's happened so far, inside the range it will close with.
- **Fixture mode:** candles read from files, for golden vectors and hand-worked cases.
- **Faults on demand:** gaps, a forming last candle, page limits, repeated and out-of-order rows, a revised candle, rate limits and errors, so each is tested on the oracle's side.
- **Never in production:** it's its own crate (`crates/mock`), which the oracle's server will take only behind a build feature release builds don't enable, refusing it under a production configuration. Mock prices in a real book would be invented numbers shown as real.

#### The pricer (ingest)

- **Runs on `FactsAccepted`** (new events may need a price; ledger publishes it for facts written through its API too) **and on `PricesObserved`** (a price may fill a gap). It keeps which events wait for which series and time, as internal, tenant-partitioned state.
- **Which events:** those the engine prices (`cost-basis-model.md` §9.2). First `Exchange` and `Income`, then the basis conversions (opening balances, transfers in with a declared cost, positive adjustments), a `ReportingCurrency` election's rate and a `Reorganization`'s cash.
- **In which currencies:** every reporting currency of the tenant's books. ledger announces them when they change (an event to be added to its contract), and ingest keeps a local copy. Facts don't depend on the book, so one observation serves every book in its currency.
- **Which sides:** each side of an exchange that isn't the quote. The engine prefers the received side within a rank and falls back to the given side (§9.2), so pricing both costs nothing and covers a received asset with no series.
- **Rule `oracle_price@1`,** for an event at `occurred_at` and a pair (asset, quote): the candle that **contains** `occurred_at`, at the finest interval stored (1m, then 1h, then 1d), from the first source on the pair's **source preference list** that has one; its **close**. A series quoted the other way round (quote in asset) is used as it is: the engine reads a price either way. Otherwise nothing is proposed.
  - **Containing, never nearest:** no earlier or later candle stands in. A gap stays a gap, the engine reports `missing_price`, and the user sees it (decision 68's reasoning).
  - **One source per pair.** Two sources at the oracle rank disagree by at least their spread, and the engine would call that `conflicting_prices` and use neither (§9.2). The preference list is versioned configuration.
  - **No chaining:** ABC/USDT and USDT/USD aren't multiplied, and USDT isn't read as USD. A derived price, if one is ever wanted, is a new rule version.
  - **A coarse candle is a weaker price:** a daily close for a morning trade can be far off. The interval is in the fact's `source`, so reporters can show it and users can override it. It's better than no price, but not as good as a minute's.
- **The fact:** `PriceObservation { asset, quote, price: the close, observer: oracle, for_event, occurred_at: the candle's close time }`, with `source: oracle:{source}:{interval}`, rule `oracle_price@1`, and the ID `pricer:{for_event}:{candle ID}`.
- **A better candle replaces, never adds:** when a finer candle or a revision arrives for a priced event, the pricer proposes the new observation and a `Retract` of the old one in one batch. An event never has two live oracle observations for one pair, which would conflict.
- **The observer is always `oracle`,** even when the source is an exchange. `exchange` is the price of the venue the event happened on, which that venue's connector records (decision 36; `cost-basis-model.md` decision 145).

## 8. No coupling between services

Services that work together always share something. The rule is that **the only thing they share is a published, versioned contract.**

| Coupling | Rule |
|---|---|
| **Code** | no imports across services' implementations. Only other services' `contract/` folders, and the `sdk/` |
| **Data** | each service owns its storage. Data reaches another service only through events, or by claim-check reference |
| **Time** | asynchronous only: a producer never needs a consumer to be running |
| **Location** | services find each other only through event types on the bus. No addresses |
| **Deployment** | contracts change additively; consumers ignore unknown fields; producers keep the previous version during a transition. Every service deploys independently |
| **Knowledge** | events ("this happened") by default. A command ("you, do this") needs a stated reason |

## 9. Secrets

### 9.1 What counts as a secret

| Secret | Held by | Risk if leaked |
|---|---|---|
| **Exchange API credentials:** key, secret and, for some exchanges (OKX, KuCoin, Bitget, Coinbase's exchange API, among others), an **API passphrase** chosen when the key was created and sent with every signed request | ingest | **critical:** reads the account; with the wrong permissions, can trade or withdraw |
| OAuth tokens, for exchanges that offer OAuth | ingest | the same, within the granted scopes |
| **Extended public keys (xpubs)** | ingest | can't spend, but reveal a wallet's whole history. Treated as secret |
| Plain wallet addresses | ingest | not secret. Treated as personal data |
| Per-user data keys, the master key | key store | unlock everything encrypted with them |
| Service credentials: database passwords, bus member secrets, identity provider client secrets, oracle provider keys | each service | infrastructure compromise |

**Never accepted, never stored:** seed phrases and private keys of self-custody (DEX) wallets. On-chain tracking needs only public information (addresses, xpubs).
- No field anywhere asks for one, and the data model has no type that could hold one (`cost-basis-model.md` D17).
- Any input that looks like one (12 or 24 BIP39 words, or a 64-character hex string where an address or xpub is expected) is rejected and discarded, never stored or logged, and the user is warned that the wallet may be compromised if they pasted it somewhere untrusted.

### 9.2 Read-only keys

Encryption limits who can read a credential. **Permissions limit what a stolen one can do,** which matters more.

- **Where the exchange exposes a key's permissions,** they're checked on connect and on every sync. **Withdrawal permission is refused. Trading permission is refused by default.** If permissions change later, syncing stops and the user is asked to fix the key.
- **Where it doesn't,** the connect flow shows a strong warning ("create a read-only key; we can't verify this one"), and the connection keeps showing it.
- **IP allowlisting is recommended** where the exchange supports it, listing ingest's outbound addresses.

### 9.3 Storage: envelope encryption

```
credential ──encrypted with──▶ per-connection key ──wrapped by──▶ master key
 (ingest storage)               (ingest storage, wrapped)          (never leaves the key management service)
```

- **One key per connection.** Disconnecting destroys it, so backup copies of the credential become unreadable immediately. It's separate from the per-tenant data key (`cost-basis-model.md` D13), which has a different purpose, so either can be rotated or destroyed without touching the other.
- **The master key never leaves the key management service.** A database dump or backup alone is useless.
- **Ciphertext records its key version,** so keys can be rotated.
- **Keys are 256-bit symmetric** (AES-256 class), and **every wrapped key records its algorithm and master-key version**, so rotation and any future algorithm change are rewraps, not migrations (`cost-basis-model.md` D18).
- **Key management sits behind a small interface:** generate a data key, wrap, unwrap, rewrap, destroy. Drivers for cloud KMS and Vault. A **local driver** exists for tests and development only, and a service refuses to start with it in a production configuration.

### 9.4 Where credentials may go

- **Only ingest holds them.** Never in events, claim-check bundles, logs, error messages, traces or metrics. Errors from exchange client libraries are sanitized, since some include request signatures or headers.
- **The public API is write-only for secrets.** After submitting, users see only metadata: exchange, label, the key's last 4 characters, detected permissions, created date, last successful sync.
- **Decryption happens only while a sync runs,** in memory, and the plain value is dropped afterwards. Garbage-collected languages can't guarantee memory is wiped, so this is best effort. The real protection is the narrow window plus read-only keys.
- **Every decryption is audited:** which connection, which job, when. Never the value.

### 9.5 Roles inside ingest

ingest does two kinds of work with very different risk: **handling untrusted input** (the public API, CSV uploads, parsing exchange exports), which is where parsing bugs come from, and **using credentials** to talk to exchanges. They run as separate roles, so a parsing bug can't reach credentials.

| Role | Does | Credentials | Network |
|---|---|---|---|
| **api** | public API: connect, list connections, upload, proposals | can **encrypt** new ones, can't decrypt; its database role can insert credentials but not read them | inbound through the gateway |
| **importer** | parses uploads and exports into proposed facts | **no access** | none beyond the bus and its storage |
| **connector** | syncs from exchanges | the **only** role with decrypt permission in the key management service, and read access to credentials | **outbound only** to exchange domains, the key management service and the bus. No public inbound traffic. Parses no user uploads |

- **They're roles of one service,** not separate services: same folder, code and contracts, started with different permissions (like flagwise's api/worker halves). They share ingest's storage, isolated by **database roles**.
- **Why not a separate connector service:** it would need to receive credentials from ingest, either over the bus (where credentials must never go) or through shared storage (which breaks no-coupling). The isolation that matters comes from permissions, not service boundaries.
- **In monolith mode** (local development) the roles can share one process, losing the isolation. **Production runs them as separate processes,** and ingest refuses to start in a production configuration with the connector combined with another role.

### 9.6 Lifecycle

| Event | What happens |
|---|---|
| master key rotation | every connection key is rewrapped with the new master key, without touching credentials |
| the user replaces an exchange key | reconnect: new credential and connection key; the old ones are destroyed |
| **disconnect** | credential deleted and connection key destroyed, immediately |
| account deletion requested | the same as disconnect, for every connection, at the start of the grace period (`cost-basis-model.md` §2.3) |
| the exchange rejects the key (revoked, expired) | the connection is marked broken, syncing stops, and the user is asked to reconnect. No retry loop against the exchange |
| suspected compromise | an operator can destroy every connection key at once: all stored credentials become unreadable, and users are asked to reconnect |

### 9.7 Service credentials

- **No secrets in the repository.** `.env` is for local development only, and an example file lists names without values.
- **Deployed environments get them from a secret manager,** injected at startup, and short-lived where possible (e.g. database credentials issued per instance).
- **Bus member secrets come from the join flow** (a one-time token exchanged for a secret), so they're rotated by joining again.

### 9.8 Transport and tokens: ready for post-quantum

- **The real quantum risk is "harvest now, decrypt later":** traffic recorded today and decrypted years from now. Stored data is covered by symmetric encryption (§9.3); traffic is covered by TLS.
- **TLS uses the library defaults,** which in current Go and rustls include **hybrid post-quantum key exchange** (X25519 + ML-KEM). Configurations never pin older protocol versions or key-exchange groups. Outbound connections to exchanges depend on what each exchange supports.
- **The allowed token signature algorithms come from configuration,** not code, checked against the identity provider's published keys. A move to post-quantum signatures is then the provider's change plus a configuration change.

## 10. Tenant isolation

**Requirement:** one tenant's data can never reach another tenant, even through a bug. No single layer is trusted alone.

### 10.1 Tenants, users and grants

| Concept | Means |
|---|---|
| **tenant ID** | who **owns** the data: the partition key everywhere (rows, objects, events, keys; `cost-basis-model.md` D12) |
| **user ID** | who is **logged in** and acting |
| **grant** | which user may act on which tenant, and how |

**For now:** at sign-up, one tenant is created with the user as its owner. Nothing about sharing is built. Because data is keyed by tenant, sharing later is purely additive.

**Later (designed, not built):**
- `Grant { tenant, user, role: owner | editor | viewer, granted_by, expires_at? }`, possibly scoped to part of a tenant (one account, reports only).
- **Invites:** the owner invites by email, which creates a pending grant; the invitee accepts after signing up or logging in.
- **Switching:** a user with grants on several tenants (an accountant, say) picks the tenant they work in. The token says who the user is, and the request says which tenant.
- **Authorization:** grants are owned by one service (likely `identity`), published as events, and **each service keeps a local copy** to check requests against. No synchronous call to an access service; a revoke takes effect within the bus delay. Grants aren't put in tokens, where a revoke would only take effect at expiry.
- **Deletion:** an owner deleting their account deletes the tenant and every grant on it. A user with only grants on other tenants loses those grants, and their actor references in those tenants are pseudonymized by the erasure saga.

### 10.2 Isolation layers

| Layer | Mechanism |
|---|---|
| **Application** | storage access requires a tenant context. There's no query path without one, so a missing filter fails loudly instead of leaking |
| **Storage** | **tenant data is protected at the storage layer, not only by application filters.** Each service chooses its storage, but must meet this requirement. **Reference implementation:** Postgres row-level security on every tenant table, with the tenant set per transaction |
| **Database roles** (reference) | **owner** for migrations only; **runtime**, which can't bypass row-level security; **system** for explicitly cross-tenant work (retention purges, the erasure saga), used rarely and audited |
| **Object storage** | tenant-prefixed paths. Claim-check references are unguessable, and a consumer checks that a reference's tenant matches the event's tenant before reading |
| **Bus** | every event envelope carries its **actor**, and every tenant event its **tenant**. Consumers set their tenant context from it. Global events (§4.1) carry no tenant and hold no tenant data |
| **Compute** | a cost-basis job is one book, so one tenant. Jobs never mix tenants |
| **Encryption** | the per-tenant data key (`cost-basis-model.md` D13): one tenant's ciphertext can't be read with another's key |
| **Caches** | the tenant ID is part of every cache key |

A service that chooses storage other than the Postgres reference brings **equivalent enforcement and equivalent checks** (§12).

### 10.3 Shared global data

Some data is global by nature and therefore **holds no personal data**: asset metadata and aliases, prices from the oracle, regime definitions and engine artifacts, exchange metadata. It lives in clearly separate tables or namespaces without tenant IDs, and a check ensures a global table never references a tenant or user. Asset metadata reaches the engine as `AssetInfo` facts in each bundle, global ones included (`cost-basis-model.md` §5): one per asset, so a tenant can't override a global asset's scale with its own. Aliases reach it the same way, as `AssetAlias` facts: one per aliased asset, so a tenant can't re-point a global alias either.

### 10.4 Actors

Every fact and event records its **actor**: a user, the system, an automatic rule, or support staff. It answers "who changed this?" (provenance, `cost-basis-model.md` D11).

### 10.5 Support access

| Access | Rule |
|---|---|
| **Metadata, always** | staff can see operational data that isn't financial: account status, connection health, sync errors and codes, job state, diagnostic kinds and counts, versions. Never balances, trades, gains or positions. Most support questions are answered here, which is one reason diagnostics carry kinds, positions and fact IDs rather than amounts |
| **Data, with the user's grant** | a time-limited, revocable grant, read-only by default, made nearly free for the user: a checkbox when opening a ticket, or a one-tap approval of a request from support. It expires when the ticket closes or after 24–72 hours. Write actions on the user's behalf need an explicit editor grant. Users may opt into standing consent ("support may view my account whenever I open a ticket") as a setting |
| **Emergency** | for cases where the user can't consent (a security incident, data corruption, a legal obligation): two staff members approve, with a written reason; time-limited, audited, reviewed afterwards, and the user is notified unless the law forbids it |
| **Never** | standing access to financial data |

**Supporting rules:**
- Staff log in through a separate identity provider (or a separate tenant of it), with mandatory multi-factor authentication. Never with user accounts.
- Staff tools are a separate admin app.
- Users can see a log of every grant and what was done under it.
- Legal requests from authorities follow their own documented process, outside support tooling.

## 11. Repository layout

### 11.1 Contracts and implementations

A **contract** is what a service promises to everyone else: a language-neutral definition of an interface or a behaviour. Protobuf, JSON Schema, encoding rules, golden vectors, OpenAPI. **Never code.** An **implementation** is a service's code.

| Kind | Lives in | May depend on |
|---|---|---|
| **contract** | `backend/<maintainer>/contract/` | other contracts |
| **shared infrastructure:** code generated from contracts, the `Bus` interface and adapters. No domain logic | `sdk/<language>/` | contracts |
| **implementation** | `backend/<service>/` (everything outside `contract/`) | its own contract, other services' contracts, `sdk/` |
| **client:** the web app, the landing page | `web-app/`, … | contracts (the public APIs) |

**Every contract has one maintainer,** who decides on it and keeps it compatible. **Stakeholders** depend on it and review changes that affect them. A contract lives in its maintainer's folder:

| Contract | Maintainer | Why | Stakeholders (review) |
|---|---|---|---|
| bus protocol (`bus.proto`) | **bus** | the hub implements it; it's the hub's interface | every SDK |
| each integration event type | **its publisher** | the publisher decides what it announces; consumers adapt | its subscribers |
| fact schemas | **cost-basis** | facts are the engine's input: it decides what each field means for the money, and must support a change before any writer emits it (`cost-basis-model.md` §3.3) | ingest, ledger (the writers) |
| canonical encoding (`c1`) and its conformance vectors | **ledger** | it's about bytes and hashing, and ledger hashes, chains and stores facts. It works on any JSON and knows nothing about fact kinds | ingest, cost-basis |
| golden vectors | **cost-basis** | they specify the engine's behaviour; only engines run them | — |
| public HTTP APIs | **the service exposing it** | its interface to clients | the web app |
| the release number | **the release process** | shared by every component | everyone |

The release number is the one item with no single maintainer, so it's a file at the root (`release.toml`).

### 11.2 Protobuf paths

`backend/` is the include root, so a file's import path starts with its service: `cost-basis/contract/proto/v1/events.proto`. That already makes it unique, so the folders don't repeat the package. **The package is declared inside the file,** by convention `zeretra.<service>.v<N>` for `backend/<service>/contract/proto/v<N>/`. A breaking change is a new `v<N>` folder next to the old one. `buf`'s `PACKAGE_DIRECTORY_MATCH` rule is turned off, replaced by a check for this convention (§12).

### 11.3 Layout

```
zeretra/
├── release.toml          # the shared release number
├── sdk/                  # per language: the Bus interface, its adapters, generated types. No domain logic
│   ├── go/               # in-process adapter + gRPC adapter
│   └── rust/             # gRPC adapter
├── backend/
│   ├── bus/              # the hub: gRPC server, in-process entry point, backbone drivers
│   │   └── contract/proto/v1/bus.proto
│   ├── ledger/
│   │   └── contract/
│   │       ├── encoding/         # c1 rules + conformance vectors
│   │       ├── proto/v1/         # BookInputReady, BookUpdated, FactsAccepted
│   │       └── openapi/          # public API
│   ├── ingest/
│   │   └── contract/
│   │       ├── proto/v1/         # FactsProposed
│   │       └── openapi/
│   ├── cost-basis/       # no public API: events only
│   │   └── contract/
│   │       ├── facts/            # fact schemas, arrival releases
│   │       ├── vectors/          # golden vectors
│   │       └── proto/v1/         # BookComputed
│   └── oracle/
│       └── contract/
│           ├── proto/v1/         # PricesObserved
│           ├── prices/           # the candle batch's JSON Schema
│           └── vectors/          # batches: their hash and event, or why they're refused
├── web-app/              # generates its client from backend/*/contract/openapi/
├── landing-page/
├── deploy/               # deployment config, including the gateway
├── tools/
└── docs/
```

**Rules:**
- **Outside a service, only its `contract/` may be used.** Never its implementation.
- **`contract/` holds no code,** and `sdk/` holds no domain logic.
- **Each `contract/` is self-contained:** it refers only to other contracts and Protobuf's well-known types. If a service ever moves to its own repository, its contract goes with it and is published from there (as a registry module or generated packages); consumers' import paths don't change. No submodules, no symlinks.
- **Reviews:** a `CODEOWNERS` entry gives each `contract/` to its maintainer, and stakeholders review the changes that affect them. CI checks that changes are compatible (additive only, previous version still supported).
- **Every implementation passes its contract's suites:** each SDK the bus conformance suite, every engine the golden vectors, every encoder the `c1` conformance vectors.
- **Each component is a virtual repo:** everything it needs to build lives in its folder (toolchain pin, lockfile, `.gitignore`, README, CI filtered to its path), and it depends only on other contracts and `sdk/`. It could be lifted out as its own repository unchanged. The root `.gitignore` keeps only the repo-wide secret patterns, as a safety net; editor and OS files belong in each developer's global gitignore.
- **Folders aren't deployments.** Several services can run in one process at first, as long as they keep separate folders, storage and contracts.
- **Folders are created when work on them starts,** not in advance.

## 12. Enforcement (planned)

Rules nobody checks erode. Following flagwise:
- **An import-boundary lint:** outside a service, nothing uses anything but its `contract/`; `sdk/` never uses an implementation.
- **A catalog check** over every `backend/*/contract/`: event names are unique, a name never changes owner across majors, every enum is open, arrival releases are no later than `release.toml`, and each Protobuf file declares the package its path implies (§11.2).
- **A text lint** for rules that only show in the source, e.g. a service's SQL naming another service's storage.
- **Each service boots alone** on its own storage, in a test.
- **A topology test suite** proving that every service can be detached and run as its own process.
- **Tenant isolation checks** (for the Postgres reference): every tenant table has a row-level security policy; no runtime role can bypass it; no global table references a tenant or user; a cross-tenant test per service proves one tenant can't read another's data. A service on other storage brings equivalent checks.

## 13. Decisions log

| # | Decision | Why | Rejected alternatives |
|---|---|---|---|
| 1 | The gateway validates with the auth provider and forwards the token; services decide authorization | only services know who owns what; no gateway logic to keep in sync | authorization in the gateway (it would need every service's ownership data) |
| 2 | Services also verify the token themselves | no implicit trust in the gateway; a request that bypasses it is still rejected | trusting the gateway |
| 3 | Services talk only over the bus | no temporal or location coupling | synchronous calls between services |
| 4 | cost-basis has no synchronous endpoint | no implicit coupling to a direct path | a direct compute endpoint for interactive cases |
| 5 | A generic bus hub with a language-neutral member protocol, every service a member | one place knows the backbone; a new language needs only a protocol client; the hub enforces schema, ownership and keys centrally | an SDK per language talking to the broker (cost grows as languages × brokers); flagwise's hybrid (core services sharing the hub's database) |
| 6 | Internal and external events | internal events change freely; only integration events are contracts | one event space for everything (every internal event becomes an unversioned contract) |
| 7 | Reliable publishing through deterministic IDs, the state table as the log, or ack-after-publish | avoids a separate outbox in almost every service | a mandatory outbox and relay in every member ("a bus on top of a bus") |
| 8 | Event catalog: one owner per type, major version in the name, key kind, open enums | ~~neutral location~~ (superseded by 25: each entry now lives in its publisher's contract) without vague ownership; breaking changes become new types; enum additions can't break consumers one release behind | contracts in the publisher's folder (consumers would know the publisher); "additive only" without an enum rule |
| 9 | Per-key order guaranteed by the hub, but money correctness never relies on it | keeps any future backbone possible | requiring per-key order for correctness (few brokers offer it natively) |
| 10 | Per-service folders under `backend/`; ~~neutral `contracts/`~~ (superseded by 25) and `sdk/` at the root | clear ownership; services move freely; one SDK per language ecosystem | a central API/edge service; contracts owned by one service; `platform/` or `libs/` umbrellas |
| 11 | `ledger` is the system of record and owns books and jobs | cost-basis is stateless; someone must own storage and orchestration | a generic "api" service bundling unrelated jobs |
| 12 | gRPC for the member protocol: unary join and publish, a bidirectional delivery stream per group, explicit credits | acks travel on the open stream (no extra round trips); built-in flow control; excellent libraries in Go and Rust; generated types | SSE + HTTP, as in flagwise (simpler and debuggable with curl, but one request per ack); everything on one stream (rebuilds request/response inside it) |
| 13 | Protobuf for event payloads | one schema language on the bus; proto3 open enums fit the open-enum rule | JSON payloads inside Protobuf bytes (two schema languages) |
| 14 | A `Bus` interface with an in-process and a gRPC adapter, held to one conformance suite | monolith and detached modes without changing service code; the in-process adapter still goes through the hub | services calling the hub directly; an in-process path that bypasses hub validation or shares its database |
| 15 | Never accept or store seed phrases or private keys | tracking needs only public information; holding them would make zeretra a custody target | accepting them "for convenience" |
| 16 | Read-only exchange keys: withdrawal refused, trading refused by default, where permissions can be checked; a strong warning where they can't | limits what a stolen key can do, which matters more than who can read it | accepting any key; refusing exchanges whose permissions can't be checked |
| 17 | Envelope encryption with one key per connection, behind a key management interface | a dump or backup alone is useless; disconnecting makes backup copies unreadable at once; the provider can be swapped | encrypting with one application key; a file-based master key in production |
| 18 | Roles inside ingest (api, importer, connector) with separate permissions | a parsing bug can't reach credentials; only the connector can decrypt, and its egress is restricted | one process with every permission; a separate connector service (credentials would have to cross a service boundary) |
| 19 | Tenant ID separate from user ID; access through grants | sharing, accountants and support access later become additive, with no data migration | partitioning by the logged-in user's ID |
| 20 | Storage-level isolation as a stated requirement, with Postgres row-level security as the reference | consistent with services choosing their own internals, while forbidding application-only filtering | requiring Postgres everywhere; application filters alone |
| 21 | Grants owned by one service, published as events, kept locally by each service | revokes take effect within the bus delay, with no synchronous call | grants in tokens (revoke only at expiry); asking an access service per request |
| 22 | Support access: metadata always, data only with a low-friction user grant, two-person emergency access | a compromised or curious staff account can't browse anyone's finances, at the cost of one click in rare cases | standing access to financial data |
| 23 | TLS with library defaults (hybrid post-quantum key exchange); token algorithms from configuration | covers "harvest now, decrypt later" at no cost; a post-quantum migration is configuration, not code | pinning protocol versions or algorithms in code |
| 24 | A manifest of fact kind versions in `BookInputReady`; `unsupported_input` with no output; a `waiting_for_engine` book state | a backstop for version skew the static writer rule can't cover; the user sees a wait, never a wrong number | partial results; a runtime capabilities event (deferred) |
| 25 | Each contract lives in its maintainer's `contract/` folder; outside a service only its `contract/` may be used; the release number is a root file | every contract has one maintainer, who decides and keeps it compatible; a service split out to its own repository takes its contract with it. This replaces the neutral `contracts/` folder (rows 8, 10): consumers now name the publisher in an import path, but the catalog already named the owner, and the bus still routes by event type | a neutral root `contracts/` (no maintainer visible, a second place to look); specs in the owner's folder linked into a root by symlinks (two import paths for one file break Protobuf's registry, and tools follow links inconsistently); git submodules (no atomic changes) |
| 26 | Facts maintained by cost-basis; the `c1` encoding by ledger | the engine decides what a fact means and must support a change first; ledger hashes and stores facts, and the encoding is independent of fact kinds | facts owned by their writer (several writers per kind, and writers can't change a fact before the engine supports it); facts in a neutral folder |
| 27 | `backend/` as the Protobuf include root; package declared in the file, not mirrored in folders | the service folder already makes import paths unique, so `zeretra/<service>/` folders would only repeat it | the conventional `zeretra/<service>/v1/` nesting (`buf`'s directory rule) |
| 28 | Facts reach ledger as a stored batch, `FactsProposed` → `FactsAccepted` | the same claim-check pattern as books; facts never travel in events | facts in event payloads |
| 29 | Pricing split in two: the oracle keeps global price series; a pricer in ingest binds a price to an event and proposes it as a `PriceObservation` | the engine reads a price only for the event it names (`cost-basis-model.md` decision 68), and prices are global data that hold no tenant's; choosing a price for an event is a matcher's kind of work, beside transfer links and Smart Spec ID | the oracle reading tenants' events (tenant data in a global service, and its provider requests would follow users' trades); the pricer in ledger (ledger accepts and stores facts, it doesn't propose them); the engine picking a price by time (rejected by decision 68) |
| 30 | The oracle publishes from its candle table (pattern 2), not by redoing work with deterministic IDs (pattern 1) | a source can answer differently on a retry, so after a crash a redone fetch could publish a known event ID with other prices: the hub drops it, and storage and consumers disagree. Publishing what's stored can't | pattern 1, which §6 first gave the oracle |
| 31 | Only closed candles are stored; a stored candle never changes, and different values for it are its next revision, announced and alerted | a forming candle isn't a price yet; every published price stays reproducible; a source rewriting history is rare and should be seen | storing forming candles; overwriting in place; ignoring a source's corrections |
| 32 | An event type's scope is `tenant` or `global`; a global event's tenant is empty, and the hub refuses either mismatch | prices belong to no tenant, and an empty tenant can't pass for one | a stand-in "global" tenant ID (it would look like a tenant and pass tenant checks); a copy of every price event per tenant |
| 33 | The oracle fetches a configured universe of series, never on a tenant's demand | its requests to outside providers then reveal nothing about anyone's trades, and the work is bounded | fetching what tenants' events need (deferred, §14: it leaks timing to providers unless widened to whole days) |
| 34 | The pricer's rule `oracle_price@1`: the candle that contains the event, at the finest interval stored, from the first source on the pair's preference list; its close; no chaining; a better candle replaces the old observation with a `Retract` | containing-only keeps a gap a gap, as decision 68 wants; one source per pair because two at one rank would always conflict; chaining would choose a path, which `cost-basis-model.md` §9.2 leaves to a writer's explicit rule | the nearest earlier candle (a stale price used silently); averaging sources; chaining through a stablecoin, or reading USDT as USD; keeping both observations when a better one arrives (they'd conflict) |
| 35 | The first source is a deterministic mock of a generic exchange API: candles as a pure function of seed, market and time, coarser ones aggregated from 1m, fixtures and faults on demand; never built into or started in production | the whole flow is buildable and testable before a real source is chosen; determinism makes its output vectors; agreement between intervals makes coarse fallbacks testable | a random or clock-driven mock (unrepeatable); a copy of a real exchange's wire format (ties the mock to one venue); a mock that can be switched on in production |
| 36 | The `exchange` observer means the price of the venue the event happened on; any other price the oracle fetches, from an exchange or not, is `oracle` | the ranks (`cost-basis-model.md` decision 69) separate the event's own market from the market in general; a Binance ticker pricing a Kraken trade says nothing about Kraken | `exchange` for any price fetched from an exchange (an oracle fed by venues would outrank itself) |
| 37 | Catalog entries are Protobuf options on each payload message (`type`, `version`, `key_kind`, `scope`, `arrives`, `meaning`), and enum values carry an `arrives` option; both defined in bus's `catalog.proto`. The owner is the contract the message lives in | the entry sits beside the schema it describes, so the two can't drift; compiled descriptors carry it to the hub and the checks with no second parser; key kinds and scopes are open enums like any other | a separate catalog file per contract (a second place to keep in step); comments (no check can read them); an `owner` field (it would repeat the path, and could disagree with it) |

## 14. Open and deferred

1. **Deferred:** the hub's internals and backbone (Postgres first, likely).
2. **Open:** who owns pushing updates to clients (`ledger` or a notifier).
3. **Open:** whether an `identity` service is needed. With an external identity provider it has little to do now, but it's the likely owner of access grants once sharing exists (§10.1).
4. **Open:** generating one public API spec per release from the services' `contract/openapi/` folders.
5. **Deferred to the first DEX integration:** how self-custody (DEX) wallets are tracked: which chains, xpubs vs. address lists, how on-chain activity becomes facts, and whether it stays an adapter inside `ingest`. It's ingestion work: the engine and the fact model already cover the concepts it needs.
6. **Open (from the flagwise comparison):** each service's internal layout; shared primitives such as an injected clock; timers; health and readiness checks; test suites for the services.
7. **Deferred:** the oracle fetching on demand, for pairs and dates tenants' events need (decision 33). If it comes, requests are widened to whole UTC days, so a provider can't read a trade's minute from them.
8. **Deferred:** outlier checks on candles (a wick, a fat-finger print). The rule reads closes, which wicks rarely touch; until then, a wrong price is fixed by a user's override.
9. **Open:** derived prices (a stablecoin's pair through its peg, cross rates), as a later pricer rule version.
10. **Open:** which real price sources come first, and each pair's source preference list.
11. **Open:** the ledger event announcing a tenant's reporting currencies, for the pricer (§7.1).
12. **Open:** market value for reporters (`cost-basis-model.md` §16): read from the oracle's series directly, or from observations with no event.
