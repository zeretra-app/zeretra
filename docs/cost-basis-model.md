# Cost Basis Engine: Model Spec

> Status: **draft for review** (2026-12-16). Captures the cost-basis engine model as settled in discussion. Written fresh: it doesn't build on v1 or on `redesign.md`. Items marked **Open** aren't decided.
>
> **Implemented so far** (`backend/cost-basis/crates/core`): the fold for `exchange/1` and the transfer kinds, and `lot_select/1`, with FIFO, LIFO, HIFO, AVG and Spec ID, the neutral planners, the diagnostics they raise, and output rounding. Checkpoints and resume, and `as_of` (§14). `period_definition/1` (§13) and `method_election/1`, with method changes at a fiscal period's start (§8.3). `retract/1` (§3.4). `opening_balance/1` and `basis_declaration/1` (§9.1). `price_observation/1` (§9.2). `income/1` (§9.3) and `fee/1` (§9.4), with the `income` and `expenses` outputs; `expense/1` and `slash/1` (§9.5); `period_close/1` and `dismiss/1`, judged by each fact's `recorded_at` (§13). `reporting_currency/1` (§10.1) and `filing_election/1` (§10.2). `rebase/1` (§9.6), `reorganization/1` (§9.7) and `adjustment/1` (§9.8). `balance_snapshot/1` and the engine's side of reconciliation (§12). `asset_info/1` and `account_info/1` (§5, §6): every scale comes from the facts. `asset_alias/1` (§5). The full output's graph, and a validator for it (§7.4). `known_as_of` (§13). Costs divided into parts kept to 18 decimals (§5), and open lots indexed (§8), measured in §21. **The core's first version is complete.** Not yet, each waiting on something outside it: the chained `facts_hash` (`ledger`'s fact hashing, decision 47) and look-ahead (the first regime with a window, decision 144).

## 1. What the engine is

A pure, deterministic calculator. It takes **facts** and returns a **graph of lots and realizations**, plus **diagnostics**.

**The core guarantee:** the same facts, book configuration and engine version always produce the same output, IDs included.

| The engine knows | The engine doesn't know |
|---|---|
| facts, assets (an ID plus a scale), scopes, account kinds and groups | markets, exchanges, data sources, users |
| methods, books, planners (regime rules), periods | asset classes, except as attributes a regime may read |
| diagnostics, checkpoints | prices, except as facts it's given |
| | data quality: completeness is the data layer's job |

The engine **never fills gaps**: no guessed basis, no implied funding, no live price lookups. It reports what it can't resolve.

## 2. One-way doors

These decisions shape persisted data and external references, so they're cheap now and expensive to change later. Everything else is kept derived and disposable (see §2.2).

### 2.1 Decisions

| # | Decision |
|---|---|
| D1 | **Fact IDs** are stable, namespaced, opaque strings: the source's natural ID (e.g. `exchange:account:fill_id`), an ID assigned once for manual entries, or a hash of canonical content. Code never parses meaning out of an ID. |
| D2 | **Every fact carries `schema_version`, per fact kind** (`exchange/1`, `transfer_in/2`), so changing one kind doesn't bump the others. Old versions are upcast (converted to the current shape) when read. Stored facts are never rewritten. |
| D3 | **A canonical encoding for hashing** is defined in the spec and used only for hashing. Protobuf encoding is **not** canonical across languages, so it isn't used for hashes. **Decided:** a strict profile of RFC 8785 (JCS), canonical-encoding version `c1`, hashed with SHA-256 (§3.1). |
| D4 | **Facts store quantities as exact decimal strings**, as the source reported them. Base-unit integers are the engine's *internal* representation only, so the asset's scale is validation, not storage. |
| D5 | **Asset identity:** opaque asset IDs. Merging identities later (two names for one asset) is done with facts (`AssetAlias`, §5), never by rewriting facts. Splitting one is a later version. One token on several chains isn't an alias: a bridge is a carry-over `Exchange` (§9). |
| D6 | **Account identity:** opaque account IDs. Kind and group membership are facts. |
| D7 | **Two timestamps on every fact:** `occurred_at` (when it happened) and `recorded_at` (when the system learned about it). `recorded_at` can't be reconstructed later, so it must be captured from the first fact. |
| D8 | **Time:** UTC with sub-second precision, plus the source's original UTC offset when known. Periods declare their time zone. |
| D9 | **Raw source data is kept immutable** (original file rows, API payloads), and each fact links to its raw record, so improved adapters can re-derive facts. *(This is a data-layer obligation, recorded here because the engine's facts depend on it.)* |
| D10 | **Every ordering input is present in facts** from day one (`source_sequence`, link references), even if unused at first. |
| D11 | **Provenance on every fact:** `source` (user, import, api, auto, synthetic, oracle) and `rule@version` for generated facts. |
| D12 | **Everything persisted is partitioned by tenant,** and carries its account. The **tenant ID** (who owns the data) is separate from the **user ID** (who is logged in and acting): at sign-up one tenant is created with the user as its owner, and access to a tenant is a grant ([`architecture.md`](architecture.md) §10). Every fact, raw record, checkpoint, bundle, close and cache entry has the tenant ID, and storage paths and keys are prefixed with it. Everything a tenant owns can be listed and deleted by tenant ID. **No structure spans tenants:** no global hash chain, no aggregate or shared row holding several tenants' data. Global reference data (assets, prices, regimes) holds no personal data. |
| D13 | **Per-tenant data keys.** Payloads that can reach a copy we can't edit (raw data, claim-check bundles, anything in backups) are encrypted with the tenant's own key, which is itself wrapped by a master key. **The keys live in a separate key store** that is never backed up together with the data, so restoring a data backup can't bring back a destroyed key. |
| D14 | **Events carry IDs and references, not personal data.** Personal data reaches the bus only by claim-check reference, or encrypted with the tenant's key. Every event carries its **tenant and actor**. The bus log and dead letters then never hold readable personal data. |
| D15 | **Each fact's hash is stored separately from its content.** Hash chains are built from the stored hashes, so a fact's content can be wiped (if a formal legal request ever requires it) without breaking verification of every other fact. Nothing beyond this is built for redaction. |
| D16 | **Every storage location has a limited retention period:** backups, old object versions, the bus log, logs, metrics. **No storage keeps data indefinitely.** Logs never contain payloads. |
| D17 | **No place for wallet spending secrets.** The fact model and every other schema have no type that could hold a seed phrase or private key, and credentials of any kind are never facts. Facts describe what happened, never how to act on an account. See [`architecture.md`](architecture.md) §9. |
| D18 | **Crypto agility.** (1) **Every stored hash names its algorithm and canonical-encoding version** (e.g. `sha256:c1:…`), so old and new hashes verify side by side. (2) **Hash-derived IDs carry their derivation version,** so a new scheme deliberately produces new IDs while old ones stay valid and deduplication never silently breaks. (3) **A hash chain may switch algorithm at a marked step,** with no rehashing of history. (4) **Symmetric encryption uses 256-bit keys** (AES-256 class), which also holds against quantum attacks. (5) **Every wrapped key records its algorithm and master-key version.** (6) **Durable signatures, if ever added** (on closes or exports, say), name their algorithm. Public-key cryptography appears only in short-lived uses (tokens, TLS), which migrate without touching stored data. |

### 2.2 Rules that keep everything else cheap

- **R1. Nothing persisted refers to derived data.** Selections reference *origins*, which are fact IDs, never remainder IDs. Links reference facts.
- **R2. Derived data is never the source of truth.** The graph, remainder IDs, checkpoints and caches can all be dropped and recomputed.
- **R3. A period close stores its frozen output**, not just a checkpoint (`ledger` keeps both beside the `PeriodClose` fact, decision 87). Old engine versions are kept as artifacts, but they're needed only to *re-derive* a close for audit, not to display it.
- **R4. Golden test vectors from the first commit.** Fact sets with expected outputs live in `backend/cost-basis/contract/vectors/`. Every engine implementation must pass them, which keeps the engine's language and internals changeable.
- **R5. Contracts evolve additively.** The engine API, the plan format and the diagnostics schema only gain optional fields, under explicit versions. Diagnostic kinds are an open set: consumers must tolerate unknown kinds.

### 2.3 Deleting an account

"Append-only" holds **within a tenant's existence.** Deleting an account deletes the tenant the user owns, with everything in it. (Once sharing exists, a user who only has grants on other tenants loses just those grants, and their actor references in those tenants are pseudonymized.) It never removes individual facts from the middle of a history.

| Request | What happens |
|---|---|
| **Delete my account** (in the app, by a formal request, or by the inactivity policy) | a **grace period** (default 30 days), then the **erasure saga**. A "delete now" option skips the grace period: it's irreversible, and an export is offered first |
| **Disconnect an exchange** | **stops syncing and deletes the stored API credentials immediately.** The facts stay and keep counting, marked as no longer syncing. Data is **never** deleted per account: deletion is all or nothing |
| **Delete a transaction or an import** | `Retract`: a correction, not an erasure. The fact leaves the books but stays in the history |

**During the grace period** the account is frozen. Syncing is stopped, credentials are deleted, the user's jobs, reconciliation and notifications are stopped (except deletion-related messages), and billing is stopped. The user can sign in only to restore the account or export the data.

**Restoring** reactivates the account with its data intact. Every connection needs a manual reconnect, and ingest backfills from the last synced point. If an exchange API returns less history than the time the account was frozen, the gap appears as a reconciliation discrepancy, which the user can fill with a CSV export.

**The erasure saga:**
1. `ErasureRequested` is published.
2. Every service that holds user data deletes it and publishes `ErasureCompleted`. That includes the user at the external identity provider and the processors (email, analytics, payment) as far as their terms allow.
3. The coordinator waits for **every registered consumer group**, so a newly added service can't be forgotten.
4. The tenant's data key is destroyed. Copies we can't edit (backups, old object versions) become unreadable immediately.
5. An audit record is written, without personal data.

**Timeline:**

```
day 0       request → frozen (grace period)
day 30      erasure saga: live data deleted, user key destroyed → backup copies unreadable
day 30 + N  the last backup holding the user expires → nothing remains, not even ciphertext
```

**Kept after deletion,** declared in the privacy policy:
- billing records, where tax law requires them, holding only what an invoice needs
- security logs, for a short declared period
- truly non-personal aggregate metrics
- the list of erased tenant and user IDs, so that **restoring a backup replays every completed erasure** before the restored data is used

Crypto-shredding is widely treated as effective deletion, but there's no explicit ruling that settles it for every jurisdiction, so the design doesn't rely on it alone: live deletion, key destruction **and** backup expiry together. Whether zeretra itself must *retain* any financial records is a legal question to confirm per market.

## 3. Facts

Facts are append-only within a tenant's existence (§2.3). Edits and deletions are new facts (`Retract`, then the corrected fact).

Common fields of every fact: `id`, `schema_version` (the kind and its version, e.g. `exchange/1`), `occurred_at`, `source`, `source_sequence?`.

**Record metadata** is stored next to each fact, never inside it: `recorded_at`, the actor, `raw_ref`, the tenant. It stays out of the canonical bytes, and so out of the hash (§3.1). The engine still receives `recorded_at` with each fact in a bundle: closes are judged by it (§13), and `known_as_of` filters on it (§15).

| Fact | Purpose |
|---|---|
| `Exchange { scope_account, give: (asset, qty), get: (asset, qty), fee?, valuation?, kind: trade \| wrap \| migrate \| … }` | **One fill.** Buy, sell, swap and currency conversion are all this one fact. An order is only a grouping. |
| `TransferOut { scope, qty }` / `TransferIn { scope, qty }` | Movement between accounts or wallets. |
| `TransferLink { out, in }` | Connects the two sides of a transfer. Its absence leaves the transfer dangling. |
| `Fee { account, asset, qty, for_event? }` | A fee paid in an asset. Naming an exchange or a transfer out, it's paid as part of it; any other is an expense (§9.4). |
| `Income { account, asset, qty, kind: staking \| interest \| airdrop \| mining \| fork \| futures_pnl \| other, accrued_at?, valuation? }` | Received at `occurred_at`: an intake at fair value (§9.3). |
| `Expense { account, asset, qty, kind: funding \| interest \| futures_pnl \| other }` | Funding payments, interest paid, futures losses and other outflows that aren't disposals: an expense (§9.5). A fee is a `Fee`. |
| `Slash { account, asset, qty }` | Loss of staked tokens: a disposal for nothing (§9.5). |
| `Rebase { account, asset, delta, evidence: balance_diff \| declared }` | A rebasing token's balance changing with no trade: the scope's lots are rescaled (§9.6). `delta` is signed. |
| `Reorganization { from, outputs: [(asset, ratio, basis_fraction?)], cash?: (asset, ratio, basis_fraction?) }` | Split, reverse split, merger, token migration, spin-off, with cash (boot) as a partial disposal (§9.7). |
| `LotSelect { spend, selections: [(asset, origin, qty)] }` | A Spec ID choice for one spending fact (an `Exchange` or a `TransferOut`), per asset it spends. |
| `MethodElection { account?, asset?, method, from_period }` | The method in force from a fiscal period's start, for every scope matching `account` and `asset` (absent = any). |
| `FilingElection { regime@version, period }` | Which regime's book is the filing book for a fiscal period (§10.2). |
| `ReportingCurrency { currency, from_period }` | The reporting currency from a fiscal period's start, an election like the method: open costs convert at one rate (§10.1). |
| `PeriodDefinition { start, end, kind: fiscal \| custom }` | A fiscal or custom period: `[start, end)` in UTC instants, no time zone. Named by its fact ID. |
| `PeriodClose { period }` | The user's "I'm happy with this": closes a fiscal period, from the close's `recorded_at` on (§13). `ledger` stores the frozen output and checkpoint beside it. |
| `PriceObservation { asset, quote, price, observer: user \| exchange \| oracle, for_event? }` | One unit of `asset` is worth `price` of `quote`, observed at `occurred_at`. The engine reads it only for the event it names (§9.2); without one it's for reporters. A user price override is one of these. |
| `BasisDeclaration { intake, cost, acquired_at? }` | Supplies the unknown basis (and date) of an intake, from the intake on (§9.1). |
| `OpeningBalance { scope, qty, basis?, acquired_at? }` | History that starts partway through: one lot, held at `occurred_at` (§9.1). |
| `Adjustment { account, asset, delta, reason }` | An accepted, unexplained quantity difference (§9.8): more is an intake of unknown basis, less leaves tracking. `delta` is signed. |
| `BalanceSnapshot { account, asset, qty }` | An observed balance at `occurred_at`, from the common `source`; negative when owed. Compared with the balance the facts state (§12). An account group's snapshot is a later version. |
| `AssetInfo { asset, scale, attributes? }` | One per asset, for the whole history (§5): the scale is used by the engine, the attributes are read only by regimes. Every asset a fact names, and the book's reporting currency, needs one. |
| `AssetAlias { asset, alias_of }` | `asset` is the same asset as `alias_of`, and always was: every fact naming it is read as naming `alias_of`, for the whole history (§5). One per aliased asset. |
| `AccountInfo { account, kind: spot \| margin \| futures, group? }` | One per account, for the whole history (§6): the kind decides what's allowed. An account without one is a spot account in no group. |
| `Retract { fact, reason }` / `Dismiss { fact, reason }` | Withdraws a fact / dismisses a fact a close holds, after review: an event is carried into the open period, a reference left out (§13). |

### 3.1 Canonical encoding and hashing

The canonical encoding turns a fact into the exact bytes that are hashed. The same fact gives the same bytes in every language, on every machine, forever (D3). This is **version `c1`**; any change is a new version, never a fix in place (D18).

**The `c1` profile** of RFC 8785 (JCS, JSON Canonicalization Scheme):
1. **RFC 8785 serialization:** keys sorted, no insignificant whitespace, its fixed string escaping.
2. **No JSON numbers, no `null`, no floating point.** Decimals and integers (`schema_version` included) are strings. An absent field is **omitted**; defaults are never filled in. The encoder **rejects** anything else rather than canonicalizing it, so a plain JCS library isn't enough on its own.
3. **Keys are ASCII `snake_case`,** so JCS's UTF-16 key order equals byte order.
4. **Timestamps** are RFC 3339, UTC, with `Z` and exactly six fractional digits (microseconds): `2026-01-02T00:00:00.000000Z`.
5. **Strings** are valid UTF-8, hashed as stored. Normalizing text is ingestion's job (§1).

**What a fact's hash covers: what happened.** The ID, kind, `schema_version`, scope, quantities and amounts, `occurred_at`, the ordering inputs, links, and the source reference (`source`, `source_sequence`). **Not** `recorded_at`, the actor, `raw_ref` or storage metadata: re-recording the same fact, or someone else entering it, doesn't change its hash. Those stay in provenance (D11) and the audit trail.

**A fact is hashed once, as stored,** and the hash is stored with it (D15). Upcasting to a newer schema when reading never changes the hash.

**Hashes** use SHA-256 with domain separation, so a hash of one kind can never equal a hash of another:

| Hash | Computed as |
|---|---|
| fact hash | `SHA-256("zeretra:fact:c1" ‖ canonical(fact))` |
| content-derived fact ID (D1) | `SHA-256("zeretra:fact-id:c1" ‖ canonical(fact without its id))`, versioned in the ID itself |
| chain step (§14) | `SHA-256("zeretra:chain" ‖ h_prev ‖ fact_hash)`, over fixed-length binary inputs, so no JSON |

Stored hashes name their algorithm and encoding: `sha256:c1:<hex>` (D18).

**Conformance vectors** in `backend/ledger/contract/encoding/` (ledger maintains the encoding) give input → canonical bytes → hash. Every implementation, in every language, passes them, like the golden vectors.

### 3.2 Schema format and storage

- **Fact schemas are JSON Schema (2020-12)** in `backend/cost-basis/contract/facts/`, maintained by cost-basis ([`architecture.md`](architecture.md) §11.1): the common fields, plus one schema per fact kind and version. The schema describes exactly the shape that's hashed and stored, so there's one representation and nothing to translate. Facts never travel in events (D14), so they don't need the bus's Protobuf.
- **Facts are stored as their exact canonical bytes** (`c1`), e.g. a `text` column, never `jsonb` (which reorders keys). A fact's hash is the hash of its stored bytes, and **nothing is ever re-encoded**, so a reader that doesn't know a newer field can't change a hash.
- **Bundles** to the engine carry the canonical facts as JSON lines, compressed, each with its `recorded_at` beside it.
- **Types in each language** are generated from the schemas where the generator is good, and hand-written otherwise. Either way they're held to the schemas by **shared fixtures**: valid facts every implementation accepts and re-emits byte for byte, and invalid ones it rejects.

### 3.3 Compatibility between releases

The engine is deployed separately from the services that write facts, so different releases run side by side. The rule is that **a reader never meets a fact it can't read**, by construction:

1. **One release number** lives in the root `release.toml`, read by every component, so a release means the same thing to Go and Rust.
2. **The fact catalog** (`contract/facts/catalog.json`) **records the release each kind version arrives in**; `0.0.0` means it came with the first release. **A published kind version never changes:** any change, including a new enum value, is the next version (`exchange/2` arrives in `0.4.0`), the way flagwise's open enums record each value's arrival.
3. **Readers first, writers one release later.** The engine reads `exchange/2` from `0.4.0`. Writers (`ingest`, manual entry through `ledger`) **refuse to write it until `0.5.0`**: the refusal is in their code, and a contract test checks that no writer emits a kind version arriving in its own release or later. An engine one release behind therefore never meets it.
4. **The engine is strict anyway,** as a backstop for what the static rule can't cover (an engine rolled back more than one release, a deployment that skipped a release). It checks the bundle's manifest **before reading it**, and every fact while parsing. An unknown kind, a newer version, or an unknown field in a known version makes the whole result `unsupported_input`, with **no output at all**. A partial result built from facts the engine doesn't fully understand is never produced.
5. **Lenient readers** (the web app, displays) may ignore what they don't know. The engine never does: an unknown field can change the money.

### 3.4 Retraction

- **A fact counts unless a `Retract` that counts names it.** Retracting a retraction brings its fact back, and that's how a correction is undone. A fact named by two retractions stays withdrawn until both are.
- **A withdrawn fact counts as if it had never been recorded,** at every time. A retraction's `occurred_at` is when it was written, not when it takes effect. A retraction isn't folded and takes no fold position, so the result is exactly the one without the withdrawn facts and the retractions. What the change means for resuming is in §14.2.
- **A withdrawn fact is never checked,** only parsed. This is how a fact the engine would refuse (§15), such as one naming an unknown asset, is corrected in an append-only history: withdraw it and write it again. A fact that doesn't parse can't be stored in the first place: `ledger` rejects it when it's written.
- **What names a withdrawn fact finds it absent.** A link to a withdrawn transfer gets `invalid_link`, and a selection for a withdrawn spend gets `invalid_selection`. An election naming a withdrawn period has no effect and gets `invalid_election` (§8.3). A correction made in steps (withdraw a period, define a new one, elect again) never stops the book on the way. Naming an ID that was never recorded is still refused, as before.
- **Refused input:** a counting retraction naming an ID that was never recorded, or retractions whose standing depends on themselves through a cycle (A retracts B, B retracts A). A counting retraction from outside the cycle decides it, so that input is accepted. A withdrawn retraction is never checked either, so a retraction with a typo is fixed by retracting it.
- **`reason`** is for people. The engine doesn't read it.
- **A `Dismiss` is not a retraction:** it says a fact is true but stays out of closed books (§13).



## 4. Ordering

The engine owns the total order of facts. Callers never sort.

1. `occurred_at`; for a `MethodElection`, its period's start
2. elections before every other fact at the same time, so facts at a period's start already use the new method
3. `source_sequence` (e.g. an exchange's fill sequence)
4. fact ID

**Causality overrides timestamps:** a linked `TransferIn` always sorts after its `TransferOut`, whatever the timestamps say (clocks differ between sources). The same holds for any linked pair.

`BalanceSnapshot` sorts after every other fact with the same timestamp.

The ordering rule is part of the engine version. A change to it is a versioned change.

## 5. Numbers

- **Quantities:** stored in facts as exact decimal strings (D4). Inside the engine they're big integers of base units, using the asset's `scale`. A fact with more decimals than its asset's scale is an error.
- **An asset's scale is a fact,** `AssetInfo`, and the request carries no other: every asset a fact names, and the book's reporting currency, needs exactly one counting `AssetInfo`. It holds for the whole history, whenever it was written: its `occurred_at` is when it was written, and `as_of` never filters it. A correction is a `Retract` and a new one, and recomputes from zero (§14.2), since every base-unit split and every written quantity depends on the scale. An asset whose base unit really changes (a redenomination) is a `Reorganization` (§9.7), not a new scale. Its `attributes` (snake_case names, string values) are for regimes; the engine never reads them. Asset metadata is global, not a tenant's ([`architecture.md`](architecture.md) §10.3): where `AssetInfo` facts are stored is `ledger`'s business; the engine reads the ones a request carries.
- **An alias makes two asset IDs one asset,** for the whole history (D5): `AssetAlias { asset, alias_of }` says `asset` always was `alias_of`, as when two sources name one coin differently. Every fact naming `asset` is read as naming `alias_of` before anything else: scopes, lots, links, selections, prices and the book's reporting currency all see only the target, and the result names only targets, with a list of the aliases applied. An alias of an alias resolves through to the last target. An aliased asset needs no `AssetInfo`, and its own is never read: its quantities are at the target's scale. An asset aliased to itself or to two targets, a cycle, and a target without a scale are refused. A fact that names one asset twice only once aliases are applied (a wrap of `XBT` into `BTC`, a price of one in the other, a reorganization issuing it) is refused like any such fact, and says so; a trade may give and get one asset. Like an `AssetInfo`, its `occurred_at` is when it was written, `as_of` never filters it, undoing it is a `Retract`, and adding or withdrawing one recomputes from zero (§14.2). **An alias isn't an event:** one asset becoming another at a time (a token migration, a redenomination) is a `Reorganization` or a migrating `Exchange`, whose realizations a regime may treat differently. A bridged token is a carry-over `Exchange` too, so a regime can still see the bridge. Where aliases come from (a global catalogue, or a tenant's own import IDs) is `ledger`'s business.
- **Costs and values:** exact ratios inside the engine, except where a cost is **divided into parts** (a node spent in pieces, a pool's spend, a split by weights or basis fractions, a pool converted into lots): each part is rounded half to even to **18 decimals** of its currency, and a part that completes the whole takes exactly what's left (a remainder takes the difference, as always). Conservation stays exact by construction, and no cost grows without bound: exact AVG costs did (§21). Conversions (a switch's rate, an inverted price) stay exact: they happen once per event and don't compound.
- **Floating point:** never, anywhere in the money path.
- **Rounding for people:** only at output (§16).
- **Quantity splits** (e.g. dividing a pool proportionally): exact ratios, then whole base units allocated by largest remainder, ties broken by origin ID. The sum always equals the total exactly.

## 6. Scopes and accounts

- **A scope is `(account or wallet, asset)`.** Each scope has its own open nodes and, under AVG, its own pool.
- **Every currency and asset has lots, including the reporting currency.** The reporting currency's gain is always exactly zero (basis = quantity), so the engine needs no special case for it. Any non-zero gain on it is a bug.
- **Spending the reporting currency appears in the output** like spending any other asset: buying with USD (when USD is the reporting currency) produces a USD realization with proceeds = basis and a gain of exactly 0. The output isn't filtered, so it stays uniform, and the zero is visible and checkable.
- **The reporting currency can change** at a fiscal period's start (§10.1). From then on the new one is the reporting currency in every rule here, and the old one is an asset like any other.
- **Account kinds** (`spot`, `margin`, `futures`) decide what's allowed. Going negative in a `spot` scope is never a short. Shorts and liabilities exist only in `margin` scopes. A kind and group are an `AccountInfo`, one per account for the whole history like an `AssetInfo`; an account without one is a spot account in no group. **This engine folds every kind as spot:** margin (§18) isn't built, so going negative in a `margin` account is a shortfall too, and futures P&L arrives as `Income` and `Expense`. The kind is checked and kept, and changes no number until margin arrives, as an engine version.
- **Account groups** tie related accounts together for reconciliation and display.
- **Unified exchange accounts** (one balance covering spot, margin and futures) don't reach the engine. The ingestion adapter splits them into virtual per-kind accounts, with synthetic linked transfers and a `group`. A known assumption: deciding which virtual account a shared balance belongs to is a convention. It's exact in total, but arbitrary in its internal split.

## 7. Graph

### 7.1 Nodes

| Node | Created by | Carries |
|---|---|---|
| **Intake** | `Exchange` (get side), linked `TransferIn`, `Income`, `Rebase` (+), `OpeningBalance`, `Adjustment` (+), dangling `TransferIn`, a `Reorganization` output | qty, cost (possibly unknown), acquired_at, origin |
| **Remainder** | a partial spend | qty, cost, acquired_at (inherited), origin (inherited), parent, created_by |
| **Pool state** | an AVG intake or disposal | Q, C, the previous state |
| **Shortfall** | a spend larger than the open quantity | qty, cost **unknown** |
| **External sink** | a dangling `TransferOut` | — |

`side: long | short` is part of the node model. Only `long` is used until margin shorts are supported.

### 7.2 Spending

- **Every node is spent whole, exactly once.** A partial spend produces a remainder.
- **Conservation, exact:** for each spend, input = consumed + remainders, in both quantity and cost.
- **One remainder for each partially spent node.** One event can produce several remainders, e.g. Spec ID across two lots.
- **Remainder cost** = node cost − consumed cost (by subtraction), so the parts add back exactly to the node's cost.
- **Spending isn't the same as disposal.** Whether a spending event realizes a gain is a planner decision (§10). A sale is both. A transfer out is only spent.

### 7.3 Identity and lineage

- **A remainder's ID is `origin@event`**, where *event* is the spending event (sale, transfer, fee, reorganization). Deterministic: no random UUIDs, no counters. For example, `f2@f3` is what's left of the lot from fact `f2` after fact `f3` took part of it. A lot spent again keeps the origin and changes the event: `f2@f5`. **A node ID is stored as the pair `{origin, event}`;** `origin@event` is only its display form. Fact IDs are opaque (D1) and may themselves contain `@`, so the string form is never parsed.
- **A node ID is unique within its scope, not globally:** a node is identified by its scope and `{origin, event}`. One event can leave a remainder and carry quantity of the same origin into another scope (a partial wrap of `f2` by `f3` leaves `f2@f3` in the give asset and creates `f2@f3` in the get asset), so `{origin, event}` alone isn't unique.
- **A node carried in** (by a linked transfer or a carry-over exchange) is `origin@event` in the destination, where *event* is the fact that brought it (the `transfer_in`, or the exchange). **Carried parts of the same origin arriving together are merged into one node:** they share the origin's date and unit cost, so nothing is lost, and the ID stays unique.
- **A shortfall** (§11) is a node with origin `shortfall:event` and unknown cost (in the reporting currency, its cost is its quantity). Carried on, it keeps that origin, and its `acquired_at` is the shortfall's event time.
- **`parent`** is stored on the derived node for cheap traversal. It's also derivable, and a validator checks the two agree (§7.4).
- **Origin is preserved** through transfers, reorganizations and carry-over exchanges, so Spec ID and holding periods survive moves.
- IDs stay stable whenever the underlying relationship is unchanged, so two versions of the graph can be diffed meaningfully.

### 7.4 Graph output

With `output: full` (§15) the result carries **the part of the graph that the facts folded in that computation made**, the same way it carries only their realizations. A node is written once, when it's created, and never changes, so the graphs of a computation cut anywhere and its resumes, appended, are the graph of the whole (§14.5). `ledger` keeps the pieces; a checkpoint carries none of it.

- **`nodes`:** every node an event created, with its `event`, `scope`, holding, `qty`, `currency`, `cost`, `acquired_at` and `parent`:
  - a lot-based node: an intake, a remainder, quantity carried in, quantity reopened at a change of reporting currency, or a shortfall. A remainder's `parent` is the node it's what's left of; a shortfall has no `acquired_at`;
  - an **AVG pool state**, named by the event that left it (§8.1): `qty` and `cost` are Q and C. Its `parent` is the state it replaced, when that held anything: a pool spent to nothing leaves no state, and the next intake's has no parent. **What an event brings into a pool flows straight into the state it leaves:** there is no intake node in an AVG scope, as the fold holds none;
  - a **transit group**, named by the transfer in it goes to and its origin, in the scope it's on its way to.
- **`flows`:** where each spent node went. A flow is one spend's quantity out of a node, at one event, with **the destinations that share its cost**: `to` lists each with its part. Quantity counts once however many destinations share it: a reorganization gives each output its fraction of the cost of the same units (§9.7), and a fee's cost is spread over the nodes it goes into. A destination is a node, pool state or transit group the event created (what's left of the node included), the event's realization, its proceeds (a fee off them, §9.4), its expense, or the **sink** (out of tracking: a dangling transfer out, or into a blocked scope). A realization is named by its event and scope; at a change of reporting currency, what's on its way to a scope is realized apart from what it holds, and both are one destination. A fee netted from what a fill receives moves no node, so it's no flow.
- **`restated`:** the costs a change of reporting currency converts (§10.1). The holding keeps its ID and costs this from the event on. What's held of the new currency flows into its realization and reopens as a node named by the switch; what's **on its way** in it is realized and restated in place, because it's still on its way, and is spent once more when it arrives.
- **Unknown stays unknown.** A flow's part is unknown when its source's cost is, and when nothing divides it: a reorganization without basis fractions (§9.7) shows where the old holding went, not what each output took.
- **Order:** fold order; within one event, by scope (account, then asset), then holding: a node before a pool state before a transit group; nodes by origin, then event (absent first). A flow's destinations are in the order above; flows from one holding at one event to the same destinations are one flow.
- **Rounding:** each cost is rounded on its own, in its currency (§16). Exact costs add up; rounded ones needn't. A realization's edges are allocated against its basis, so a flow into a realization may differ from the edge by a minor unit when rounded, never when exact.

**What the graph keeps, and the core's `verify` checks** (the tests run it on every result; `ledger` can run it on what it stores): every node is created once; every flow comes from a node and goes to what its event created, or to its event's realization, proceeds or expense; **every node is spent whole, exactly once:** its flows are at one event, their quantities add up to its quantity and their exact costs to its cost then, in its currency then (the one exception: a transit group realized in place at each switch to its own currency it waits through, then spent once more when it arrives); a remainder's parent is the node whose flow made it, and a pool state's parent the state of its scope spent at its event; quantity carried in comes from a flow of its origin (or a pool's), unless it was reopened at a switch; what flows into each realization is its edges; every node not spent is open at its cost, or in transit at its cost, unless its scope is blocked.

## 8. Methods

A method is a **matcher** (which nodes, how much) plus a **coster** (what basis each consumed part carries).

| Method | Matcher | Coster |
|---|---|---|
| FIFO | oldest first | per node: qty × node unit cost |
| LIFO | newest first | per node |
| HIFO | highest unit cost first | per node |
| Spec ID | from `LotSelect` facts | per node |
| AVG (moving) | none needed for cost | pool: qty × C/Q |

**Tie-breaks are part of each method's spec.** Open nodes are kept indexed in these orders, so a spend reads only the nodes it takes (§21). Note that **HIFO's choice of nodes depends on the reporting currency**, because costs are measured in it.

| Method | Order |
|---|---|
| FIFO | `acquired_at`, then origin (fact origins before shortfall origins, then by ID, byte order), then the fold position of the event that started the node's line (a remainder keeps its node's), then the node's ID, so no two nodes tie |
| LIFO | FIFO's order, reversed |
| HIFO | unit cost, highest first, then FIFO's order |

### 8.1 AVG

- **A pool state chain per scope.** Each intake or disposal produces a new pool state, so the chain is append-only, and the latest state is the AVG checkpoint.
- **C and Q are kept exactly**, and the average is never stored rounded. A spend's cost is its share of C to 18 decimals (§5), and the pool keeps exactly the rest. An event's slices from one pool (one per origin it crosses) are divided together, so the one that empties it takes exactly what's left.
- **Q = 0** means the next intake starts a fresh state. C must be exactly 0 at that point (asserted).
- **The pool tracks its origins, oldest first (FIFO tracking).** A spend takes quantity from the oldest origins first, each piece costing qty × C/Q: cost comes only from the average, origins and dates from the tracking. Σ part qty = Q always. Transfers and wraps out of a pool carry those origins, not a new one, so quantity keeps its origins and dates between scopes with different methods; a holding period under AVG, if a regime needs one, comes from the same tracking. The output shows one edge per pool state, however many origins a spend crossed.
- **Open:** periodic (total) average as a second coster. Its results aren't final until the period closes.

### 8.2 Spec ID

- **Every spend chooses, not only disposals.** Sales, swaps, transfers out, wraps and fees all decide which lots move, and that decides later gains, so each needs a selection. One `LotSelect` names the spending fact and gives entries per asset it spends: a swap's give side and a fee in a third asset are two scopes, and after a wrap one origin can exist in two assets. Writing selections for routine spends is a declared auto-accept rule's job (`source: auto, rule@version`, §12), not the engine's.
- **Selections reference origins.** The engine resolves each origin through lineage to its open node(s) in the spend's scope.
- **Several open nodes with the same origin in one scope** (e.g. after a transfer away and back) are treated as **one selectable pool for that origin, consumed oldest node first**. Across origins, the chosen nodes are consumed in FIFO order, so edges come out in a fixed order. When the give side and a fee share an asset, one selection covers both, and the give side takes the first part of the chosen nodes in that order.
- **A spend needs no selection when there's no choice:** it takes everything open (any excess is a shortfall), or every open node has one origin. A selection given anyway is still validated.
- **No fallback method.** A spend that needs a choice and has no selection is **pending**. Suggesting selections is Smart Spec ID's job: it proposes `LotSelect` facts, and the user accepts them.
- **The one exception is the reporting currency:** with no selection, its spends go FIFO. Its basis is its quantity and its gain is 0, so which lots are chosen can't change any value, only node IDs (a property test holds the engine to this). An invalid selection there is a warning and FIFO is used, never a block: blocking it would stop every purchase after it for a choice that changes nothing. The exception follows the book's reporting currency, not the asset: USD in a EUR book needs selections.
- **Validation:** selected quantities sum to what the spend takes from open nodes (a shortfall can't be selected); each origin resolves to open quantity in scope; nothing is over-selected; each origin appears once (duplicates are merged). Every asset named must be one the spend spends from. **Two `LotSelect`s for one spend** conflict, and neither is used: a correction is a `Retract` of the old one, never "the latest wins".
- **The order of entries within one selection doesn't affect the result.**
- **Adding a selection to a past sale is a backdated fact.**

### 8.3 Method changes at a period boundary

- **A `MethodElection` takes effect at the start of the fiscal period it names,** whenever it was written. Naming a custom period, or no period, is refused input. If its period is withdrawn (§3.4), the election has no effect and gets `invalid_election` at itself, sorted at its own `occurred_at`.
- **It covers every scope matching its `account` and `asset`** (absent = any). **The most specific election covering a scope wins:** account and asset, then asset, then account, then neither (the whole book), then the book's own method. Asset ranks above account because method rules usually follow the kind of asset. Specificity outranks time: an asset's election made in 2026 still wins over a whole-book election in 2028. An election stays until another for the same target replaces it; removing one is a `Retract`.
- **Two elections for one target taking effect at one time** are refused input: any result would use a method nobody chose. `ledger` rejects the second when it's written.
- **`book.method` is the method before any election.** A what-if with another method is a request without the election facts.
- **Scopes convert when the election takes effect,** as an event named by the election:

| Transition | Rule |
|---|---|
| between lot-based methods | nothing changes. Open nodes stay, and only the matcher changes |
| lot-based → AVG | open nodes merge into the pool: Q = Σ qty, C = Σ cost, keeping their origins (§8.1) |
| AVG → lot-based | one node per origin the pool tracks, `{origin, event: election}`, costing C × q/Q exactly, with its origin's date and fold position |

For AVG → lot-based:
- **Neutral default:** one node per tracked origin, at the average cost. FIFO tracking decides which origins remain; it has precedent (US average basis for mutual funds). Proportional shrinking, where every spend shrinks every origin by the same share, is rejected: each spend would need a rounding allocation, and fragments of origins would never go away.
- **Regime option:** a single forwarded node.
- **Invariant:** Σ cost = pool C and Σ qty = pool Q, exactly, using whole base units.
- **A scope holding nothing is dropped,** not converted: it starts with the new method when something enters.

## 9. Event semantics

| Event | Spends | Creates | Realizes (core book) |
|---|---|---|---|
| `Exchange` (trade) | nodes of the give asset | an intake of the get asset, basis = the valuation | yes |
| `Exchange` (wrap / migrate) | nodes of the give asset | get-asset nodes **carrying** basis, date and origin | no (carry-over) |
| linked transfer | source nodes | destination nodes carrying basis, date and origin | no |
| dangling `TransferOut` | nodes → external sink | — | no (diagnostic: left tracking) |
| `OpeningBalance` | — | one intake: its `basis`, else a declared one, else **unknown**; dated `acquired_at` (§9.1) | — |
| dangling `TransferIn` | — | an intake with **unknown** basis, unless declared (§9.1). **Reporting currency:** basis = quantity, so the basis is known and **no diagnostic** is raised | — |
| `Fee` | nodes | — | paid as part of the event it names, like its own fee; otherwise an expense (§9.4) |
| `Income` | — | an intake at fair value (§9.3) | income recognized |
| `Expense` | nodes | — | an expense of its kind (§9.5) |
| `Slash` | nodes | — | a disposal at proceeds 0; in the reporting currency, an expense (§9.5) |
| `Rebase` + / − | the scope's nodes | the same origins, rescaled to the new balance, cost and dates kept (§9.6) | no |
| `Reorganization` | every open node of `from`, in every scope | per output: qty × ratio (rounded down), basis × basis_fraction, carrying date and origin (§9.7) | only the cash (boot): a partial disposal |
| `Adjustment` + / − | − : nodes → external sink | + : an intake of **unknown** basis, unless declared (§9.8) | no |

**Notes:**
- **Valuation of an exchange:** the trade's own executed price when one side is the reporting currency. Otherwise its own valuation or a `PriceObservation`, by the precedence in §9.2.
- **A swap fee** paid in the give asset, the get asset or a third asset is its own spending event within the swap.
- **Each fill is its own event,** so each fill creates its own lot.
- **Fees in the neutral book** aren't disposals. The fee's nodes are spent (in the give asset, together with the give side, as one spend), and their cost goes into the basis of the lot the fill acquires. When the fill acquires the reporting currency (whose basis must equal its quantity), the fee's cost reduces the proceeds instead; when it acquires nothing, the cost is an expense (§9.4). A fee in the get asset is taken from what arrives; one that takes all of it makes what arrived, at its value, an expense too. In a carry-over exchange, the fee's cost is split across the carried nodes by quantity. Regimes that treat paying a fee in a non-reporting asset as a disposal override this.
- **A wrap or migration into the reporting currency is a trade:** a reporting-currency node's cost is its quantity, so basis can't be carried into it.
- **A carry-over exchange scales quantity, not cost:** the received quantity is split across the carried origins by largest remainder, in proportion to what each gave (§5). An origin allotted zero units gives its cost to the origin allotted the most.
- **A linked transfer that arrives with less than left** carries all the basis: the difference was a network fee, and the arriving quantity is split across origins like a carry-over exchange. In the reporting currency, the difference is an expense instead (§9.4). **One that arrives with more** brings the excess as an intake of unknown basis (`unknown_basis`), except in the reporting currency.
- **`Reorganization` covers splits, reverse splits, mergers, migrations and spin-offs** (§9.7). Its `basis_fraction`s, the cash's included, sum exactly to 1, or none is given and every output's cost is unknown. Cash in lieu of fractions is a separate `Exchange`.

### 9.1 Opening balances and basis declarations

- **An `OpeningBalance` is one lot,** held at its `occurred_at`. A position made of several lots is several facts. `acquired_at` (default: `occurred_at`) dates the lot: its place in FIFO order and its holding period. So a lot opened partway through the history but acquired years before is spent before purchases made in the meantime. A lot acquired after the balance that holds it is refused input.
- **A `BasisDeclaration` supplies the cost, and optionally the date, of an intake of unknown basis:** the part of a `TransferIn` no link explains (all of a dangling one, or the excess of one that arrives with more than left), an `OpeningBalance` without a basis, or a positive `Adjustment` (§9.8).
- **It holds from the intake on,** whenever it was written, so everything the intake later feeds (transfers, wraps, AVG pools, sales) carries the declared cost. Like links and selections, it's read before the fold. A declaration written after a sale changes that sale: `ledger` resumes from the intake (§14.2), and a closed period holds it for review (§13).
- **It must name an intake of unknown basis.** It can give a date only when the intake has none of its own, and no later than the intake's `occurred_at`. Anything else gets `invalid_declaration` and isn't used. A known basis isn't overridden this way: correcting a valuation is a `PriceObservation`'s job. Two declarations for one intake get `conflicting_declarations`, neither is used, and the intake stays unknown. A correction is a `Retract` of one of them.
- **A basis, opening or declared, is used as given only when it's in the book's reporting currency.** In another currency it's converted by a price observed for the intake (§9.2), and without one the cost is unknown with `missing_price`: facts don't depend on the book, so a basis in EUR is right for a EUR book and needs converting for a USD one. **In the reporting currency** the basis is always the quantity, and no basis is read: an opening balance's is ignored, and a declaration for such an intake isn't read, with no diagnostic (in another book it would be). A declared date holds in every book.
- **A basis may be zero** (a gift received at zero cost): values use the common `value` building block, which allows zero, while quantities stay positive.

### 9.2 Price observations

- **An observation values only the event it names** (`for_event`). The engine never picks a price by time: which candle or quote applies to an event is the writer's choice, made by naming the event. One with no event isn't read by the engine; reporters use it for market value (§16). Like a declaration, it's read before the fold, so a price written after the event values it.
- **What it can value:** an `Exchange` with no reporting-currency side, the basis of an intake given in another currency (an `OpeningBalance`'s, or the declared cost of a `TransferIn` or an `OpeningBalance`), the rate a `ReportingCurrency` election changes at (§10.1): the old currency in the new, or the other way round, and the cash a `Reorganization` pays (§9.7). A positive `Adjustment`'s declared basis converts like a transfer in's. An election to the currency in force needs no price. An observation for anything else, or for a fact that isn't there, gets `invalid_price` and isn't used. One that names a valid event the book doesn't need a price for (a trade against the reporting currency, an intake whose basis is in it) is ignored with no diagnostic: in another book it may be needed.
- **A price is read either way, never chained.** "1 EUR = 1.1 USD" also gives the USD book a EUR price and the EUR book a USD price (1/1.1). Two observations aren't combined (ABC in EUR, EUR in USD): choosing a path would be the engine guessing. The writer records the derived price as its own observation.
- **Precedence for an exchange,** highest first: a **user** override, the exchange's **own valuation** (its `valuation` field, converted by the same rules when it's in another currency), the price of the venue the event happened on (**exchange**), then the **oracle**, which covers every other source, exchanges' public prices included (decision 145). The first rank that gives any price decides. Within a rank, a price of what's **received** is preferred to a price of what's **given**. A basis conversion has no own-valuation rank: user, exchange, oracle.
- **Disagreement is a conflict.** Observations of the deciding rank that give different prices for the same side get `conflicting_prices` at each, and the value is unknown (`missing_price`). Lower ranks aren't used: a fallback would hide that the data disagrees. A `Retract` of one, or a user override, resolves it. Observations that agree are one answer.
- **A price isn't a basis.** An observation never supplies an unknown basis (an intake with none, or a dangling transfer in): that's a `BasisDeclaration`. It converts a basis that's stated.
- **An exchange valued by a user's override** has its realization flagged `override_valued`. Conversions are not flagged.

### 9.3 Income

- **An `Income` is an intake at fair value,** held from its `occurred_at` (when it was received), and that value is recognized as income: one `income` entry per fact, with its kind and `accrued_at`. The lot's origin is the income fact and its date is `occurred_at`.
- **Fair value:** in the reporting currency, the quantity. Otherwise the ranks of an exchange (§9.2) with one side, the asset received: a user's override, the income's own `valuation` (converted when it's in another currency), a venue's price, the oracle. Without a price, the value and the lot's cost are unknown: `missing_price`, and the entry is `incomplete`. An observation for the income fixes it; a `BasisDeclaration` can't name an income.
- **`kind` and `accrued_at` are for regimes and reporters.** The neutral book treats every kind alike: fair value, including airdrops and forks (a zero basis for them is a regime's choice). `accrued_at` (when it was earned) isn't read.
- **Income is recognized whatever its scope's state.** In a blocked scope the lot isn't created (nothing there is shown), but the income is still known.

### 9.4 Fees and expenses

- **A `Fee` naming an exchange or a transfer out is paid as part of it,** at the event's position and under its ID, wherever the fee fact sits in time. For an exchange it's exactly the exchange's own fee: the same fee recorded inline or on its own gives the same books. Several fees for one event are summed per scope with its own fee; they add up, they don't conflict. A Spec ID selection for the event covers them.
- **Its cost goes where the event's own fee's would:** into what the fill acquires, else off the proceeds, else an expense (§9). For a **linked transfer out**, into what arrives, split across the arriving nodes by quantity: the fee changes no quantity that moves, only the cost of what arrives. In the reporting currency, whose basis is its quantity, it's an expense. For a **dangling** transfer out, an expense, while the rest leaves tracking.
- **Any other fee is an expense** at its own time: one with no event, or naming a fact of another kind (a deposit, an income: nothing carries it). One naming a fact that isn't there also gets `invalid_fee`: the asset still left, so the quantity flow is known.
- **The `expenses` output** lists cost that left tracking as an expense, one entry per event and scope, with the quantity and the cost (`incomplete` when unknown, e.g. a fee paid from a blocked scope): fees nothing carries, what a fill's fee took when it took all that arrived, and the part of a reporting-currency transfer that didn't arrive. A dangling transfer out and anything flowing into a blocked scope still leave tracking without an expense: they aren't consumed. Each entry has a `kind`: `fee` for all of those, an `Expense`'s own kind, or `slash` (§9.5).

### 9.5 Expenses and slashes

- **An `Expense` is a fee on its own, of its kind:** its lots are spent (by the method, or a `LotSelect` naming it) and their cost is an expense, whatever the asset. No gain is realized, as for fees (§9 notes): a regime that treats paying in an asset other than its currency as a disposal at fair value overrides it. Its kinds are `funding`, `interest`, `futures_pnl` and `other`; a fee is a `Fee`.
- **A `Slash` is a disposal for nothing:** its lots are spent like a disposal's (by the method, or a `LotSelect` naming it) and realized at proceeds 0, so their basis is a realized loss, with edges for each lot's date. Regimes that disallow the loss, or treat it as an expense, override it. **In the reporting currency**, whose gain is always 0 (§6), it's an expense of kind `slash` instead.

### 9.6 Rebases

- **A `Rebase` rescales its scope:** a rebasing token's balance changes with no trade, so the lots it holds grow or shrink in proportion. The new balance is split across the scope's origins by largest remainder (§5), in proportion to what each held; each origin's node keeps its cost and date and is named by the rebase (`{origin, event: rebase}`); an origin allocated nothing gives its cost to the origin allocated the most. No income and no realization: the holder owns the same share of the supply. It's a carry-over of the scope into itself, like a carry-over exchange (§9 notes). A regime that taxes a positive rebase as income overrides it.
- **When there's nothing to rescale, it's a transfer no link explains:** in the reporting currency (whose cost is its quantity), in a blocked scope, when nothing is held, or when the decrease would leave nothing. More is a dangling transfer in (an intake of unknown basis, the reporting currency at its quantity); less is a dangling transfer out, leaving tracking with `left_tracking`, and a shortfall beyond what's held.
- **`evidence`** (`balance_diff`, inferred from a balance difference; `declared`, from the token's own record) is for people and reconciliation. The engine treats both alike. A rebase is not an intake a `BasisDeclaration` can name, nor a spend a `LotSelect` can: it takes every lot.

### 9.7 Reorganizations

- **Every holding of `from`, in every account, is spent whole and replaced.** Each output issues `ratio` whole units per whole unit held, **rounded down to whole base units per scope**; when that drops anything, `fractional_output` (a warning) is raised at the output's scope. What's dropped is usually paid as cash in lieu, which is its own `Exchange`. The issued quantity is split across the holding's origins by largest remainder (§5), each node keeping its origin's date and named by the reorganization.
- **The basis is divided by `basis_fraction`:** each output takes its fraction of each origin's cost, exactly (fractions of exact costs, §5). An origin issued none of an output gives its share to the node issued the most of it. What would go to an output that issues nothing, at all, goes to the others in proportion to their fractions; if no part receives anything, the cost leaves tracking. An output (or the cash) whose fraction is 0 still takes its share, 0: the graph shows where it came from (§7.4), and the cash's realization has an edge per origin, at 0. An output into a blocked scope isn't created, and its share of the cost leaves tracking.
- **Cash is a partial disposal (boot):** the `cash` field, and an output in the reporting currency, arrive as one node per scope (origin: the reorganization), at their value: the quantity in the reporting currency, otherwise a price observed for the reorganization (§9.2), or unknown with `missing_price`. One realization per holding, of its whole quantity: proceeds the cash's value, basis the cash's fraction of the cost, an edge per origin. Without a price the proceeds are unknown (`incomplete`).
- **Basis fractions are all given, or none is.** Given, they must sum to exactly 1; each asset is issued once; cash is never the asset reorganized: anything else is refused input. With none, every output's cost is unknown (`unknown_basis` at each output scope), and so is the cash's realized basis: an outcome the issuer's statement (a `Retract` and a corrected fact) fixes.
- **A blocked holding, or one waiting for a Spec ID choice, issues nothing that can be known:** every scope it would issue into, the cash's included, is `blocked_upstream`, like a carry-over exchange out of a blocked scope. A holding in transit (between a linked out and its in) isn't reorganized: what arrives is the old asset, and a later reorganization fact handles it.

### 9.8 Adjustments

- **An `Adjustment` is a transfer nothing explains,** accepted by the user after reconciliation (§12). **More** is an intake of unknown basis (`unknown_basis`), which a `BasisDeclaration` can supply, date included; in the reporting currency it arrives at its quantity. **Less** is spent by the method (or a `LotSelect` naming it) and leaves tracking with `left_tracking`, with no gain or loss: the cause isn't known, so neither is a disposal. Beyond what's held, the rest is a shortfall.
- **`reason`** is for people: the engine doesn't read it.

## 10. Books, planners and regimes

- **A book is** `(method, reporting currency, regime@version, engine version)`, the method and currency as they are before any election among the facts. Each book is its own fold over the shared facts, with its own open nodes. Books don't override each other.
- **The core book** uses neutral planners. It's always computed and serves the economic or portfolio view.
- **A regime book** uses a regime's planners. It's computed on demand, or when elected for filing. The user chooses which books to view, and `FilingElection` marks the filing book.
- **Planners:** for each event, `plan(event, view) → Plan`. A regime overrides only the events it cares about, usually by calling the default planner and adjusting the result. Regimes inherit from each other (neutral → regime 2026 → regime 2027), so the difference between versions reflects the change in law.
- **A plan is data:** spend, create, realize, adjust, diagnostics. The core validates every plan before applying it. It must spend only open nodes, once each; conserve quantity and cost (except declared intakes, outflows, realizations and adjustments); touch only declared scopes; and use only its view (no I/O, clock or randomness). A plan that fails validation becomes a `regime_violation` diagnostic.
- **Look-ahead:** a planner may read later facts read-only, e.g. for wash sales or UK 30-day matching. The regime declares its window W. Realizations within W of the last known fact are `provisional`.
- **Reporting-only rules** run in a reporter after the fold: holding-period classification, exemptions, period grouping, rounding mode and decimal places.

### 10.1 Changing the reporting currency

- **A `ReportingCurrency` election takes effect at the start of the fiscal period it names,** like a method election (§8.3): sorted there, before every other fact at that time, whenever it was written. Naming a custom period or no period, a currency without a scale, or two elections taking effect at one time, is refused input. One whose period is withdrawn has no effect and gets `invalid_election` at itself. Electing the currency in force changes nothing.
- **Every open cost converts at one rate:** what one unit of the old currency is worth in the new one, from a `PriceObservation` naming the election (§9.2), by the usual ranks. That's the neutral rule; it's how a change of functional currency is translated (IAS 21: every item at the rate on the date of the change). Nodes keep their identity and date; only their cost is restated, exactly. A regime that restates lots at their acquisition rates, or deems everything sold and bought at the switch, overrides it.
- **The new currency's own holdings are realized at the switch,** in the old currency, and reopened at their quantity. A reporting-currency node's cost is its quantity (§6), so its old cost can't be converted into it: the difference is the gain or loss on holding the new currency while it was a foreign one, made before the switch. The realization's event is the election, its proceeds the holding's worth at the rate, its basis the old cost, with an edge per node (or the pool). What reopens is one node per origin (`{origin, event: election}`), with its origin's date, or the pool at its quantity, named by the election.
- **Money on its way** between a linked out and its in converts the same way: its cost at the rate, or, when it's the new currency, realized like a holding, with an edge for each origin on its way (`transit`), and arriving at its quantity.
- **Without a rate,** every converted cost is unknown, with `missing_price` at the election (only when something is held then; a conflict raises `conflicting_prices` too). The new currency's holdings still reopen at their quantity, realized without proceeds. An empty AVG pool costs exactly 0 in any currency, so what enters it later keeps a known basis.
- **Every money value says its currency:** a realization, income or expense is in the reporting currency in force at its event, and an open holding in the one in force at the end. A switch's realizations are in the old currency. Each is rounded to its own currency's minor unit (§16).
- **A blocked scope isn't converted:** nothing reads it again.

### 10.2 Filing elections

- **A `FilingElection { regime, period }` says which regime's book is filed for a fiscal period.** It changes no number in any book. A result lists the periods its own book is elected to file (`filing`), by period start; a regime the engine doesn't have is accepted, because the election is for another book.
- **One per period:** naming a custom period or no period, or two filing elections for one period, is refused input. Changing the choice is a `Retract` and a new election. One whose period is withdrawn has no effect and gets `invalid_election` at itself.
- **It's an election** for closes (§13): it changes its period from its start, so one written after that period is closed is held.

## 11. Diagnostics

The engine finds problems and explains them. The data layer and UI decide how to present them and help the user fix them.

```
{ kind, severity: error | warning, at, scope, blocks?, affects?, downstream?, resolve }
```

**The blocking principle:** if the *quantity flow* can still be determined, the engine continues, with unknown values flagged. If the quantity flow itself is unknown, the engine blocks from that point.

| Kind | Severity | Behaviour |
|---|---|---|
| `pending_selection` (Spec ID) | error | **blocks** the scope from the disposal onward, and any scope it feeds through transfers |
| `invalid_selection` | error; **warning** for the reporting currency | **blocks**, the same way (in the reporting currency: FIFO is used instead). Raised at the spend, per scope; a `LotSelect` naming a fact that doesn't spend gets it at itself, and blocks nothing |
| `conflicting_selections` | error | at each `LotSelect` naming the same spend: none is used, so the spend's scopes needing a choice get `invalid_selection` |
| `shortfall` (spend > open qty) | error; **warning** for the reporting currency | a shortfall node with unknown basis. The realization is partially computed; later results are provisional |
| `unknown_basis` (dangling in, opening balance or positive `Adjustment` not declared, a `Reorganization` without basis fractions) | error | non-blocking. Every realization touching it is incomplete. **Never raised for the reporting currency,** whose basis is always its quantity |
| `missing_price` | error, in books that need the value | non-blocking. The affected value is unknown: no price for the event (an exchange, an income, a basis to convert, a reporting-currency switch: every converted cost, §10.1), or a conflict (§9.2) |
| `invalid_fee` | error | a `Fee` naming a fact that isn't there (§9.4). It's paid as an expense at its own time |
| `invalid_close` | error | a `PeriodClose` naming a withdrawn period (§13). It closes nothing |
| `held_for_review` | warning | a fact a close holds (§13), at its place: computed as if absent; later periods may change |
| `carried_forward` | warning | a dismissed event (§13), at the closed periods' end where it's folded |
| `invalid_price` | error | a `PriceObservation` naming a fact that's absent or that no book prices (§9.2). Not used |
| `conflicting_prices` | error | at each observation of the deciding rank that disagrees with another for the same side of one event. None is used, nor any lower rank |
| `left_tracking` (dangling out, negative `Adjustment`, a `Rebase` that leaves nothing) | warning | the nodes went to the external sink |
| `fractional_output` | warning | a `Reorganization` output rounded down to whole base units in a scope (§9.7): what was dropped is cash in lieu, its own `Exchange` |
| `unexplained_balance_change` | warning | a `BalanceSnapshot` that differs from the balance the facts state (§12); `qty` is the size of the difference, the `reconciliation` entry its sign. Non-blocking |
| `conflicting_snapshots` | warning | at each `BalanceSnapshot` of one scope and time that disagrees with another: none is compared |
| `late_facts_in_closed_period` | warning | the facts are held (§13) |
| `stale` | error | a recalculation is queued or held. Affected numbers are marked as updating |
| `invalid_link` | error | a `TransferLink` that doesn't connect an existing `TransferOut` to an existing `TransferIn` of the same asset. Ignored: both sides stay dangling |
| `conflicting_links` | error | a transfer side named by more than one valid link. All of its links are ignored |
| `hifo_unknown_basis` | error | **blocks** the scope (the HIFO caveat below) |
| `blocked_upstream` | error | **blocks** a scope fed by a blocked one: a linked transfer or carry-over exchange out of it, or a reorganization of it (§9.7) |
| `regime_violation` | error | a bug in the regime |
| `invalid_declaration` | error | a `BasisDeclaration` naming something other than an intake of unknown basis, or giving a date it can't (§9.1). It isn't used |
| `conflicting_declarations` | error | at each `BasisDeclaration` naming the same intake: none is used, so the intake's basis stays unknown |
| `overlapping_periods` | error | a fiscal `PeriodDefinition` overlapping one that sorts before it, raised at the later one. Non-blocking: nothing reads periods yet |
| `invalid_election` | error | a `MethodElection`, `ReportingCurrency` or `FilingElection` naming a withdrawn period (§3.4). It has no effect. Non-blocking |

**HIFO caveat:** unknown costs make HIFO's choice of nodes uncertain, so in a HIFO book an unknown cost **blocks** later matching in that scope. A spend that takes everything open needs no choice, so it doesn't block.

**A blocked scope** produces nothing from its blocking event on: no realizations, no spends, no intakes, and no open nodes in the output. Events that touch it still compute what they can: a trade out of a blocked scope still brings in the get side at its value.

## 12. Reconciliation

- **The data layer supplies `BalanceSnapshot` facts** from any source (exchange API, upload, on-chain read): one asset in one account at `occurred_at`. Zero is a balance; a negative one is owed (a margin account's borrowing).
- **The engine compares** observed and computed quantity exactly, per scope. There's no tolerance: a quantity either matches or it doesn't. Account groups (§6) are a later version of the fact, once groups exist.
- **The computed balance is what the facts state:** what the facts folded before the snapshot move into and out of the scope, as they state their quantities (a snapshot sorts after every other fact at its time, §4). It's the same in every book and method, it's known in a blocked scope, and it goes **negative** when more left than came in: after a shortfall the lots hold nothing, but the balance keeps what's missing, so the difference is exactly what's unexplained. A fee paid as part of an event moves with the event; money between a linked out and its in is in neither account; a held fact doesn't count, a carried one counts from where it's carried to.
- **What's held**, beside the balance, is the same changes never below zero: a spend beyond it is a shortfall. It's what every method's lots hold in a scope that isn't blocked (a shortfall's size doesn't depend on which lots are spent), and it's what a `Reorganization` replaces in the balance (§9.7), in every book alike.
- **The result lists each snapshot** under `reconciliation`, in fold order: observed, computed, `difference` (observed − computed) and `status`. `differs` also raises `unexplained_balance_change` at the snapshot, with the size of the difference. Snapshots of one scope at one time that disagree are `conflicting`: none is compared (no difference), with `conflicting_snapshots` at each. Snapshots that agree (`1` and `1.00`) are each compared.
- **A snapshot changes nothing:** no number, node, diagnostic of another fact, or fold position. It's an observation about the books, so a close never holds it (§13): a late snapshot is compared with the books as they stand.
- **A reconciler** (in the data layer) proposes explaining facts: a missing import, `Rebase`, `Fee`, `Income`, `OpeningBalance`, or `Adjustment`. The user accepts them, or a declared rule auto-accepts them (recorded as `source: auto, rule@version`, and retractable).
- **Rule changes** don't rewrite the facts an older rule produced.
- **Hints the reconciler can give** for negative spot balances (which are always data problems): a tiny difference suggests rounding; an intake just after suggests ordering; a gap before the first fact suggests an opening balance; otherwise, a missing import.

## 13. Periods, closes and late facts

- **Periods** are defined by `PeriodDefinition`: `[start, end)`, both UTC instants. The engine knows no time zones. A period in local time ("FY2026 in Jakarta") is turned into instants once, by whoever writes the fact, from the user's time zone; the UI may show it in the user's current zone. A period is named by its fact ID. A regime can supply its default fiscal calendar.
- **Fiscal periods never overlap; custom periods may overlap anything** (they're lenses for reports). Periods are half-open, so back-to-back periods share a boundary without overlapping. A fiscal period overlapping one that sorts before it gets `overlapping_periods`, at itself only, so a diagnostic never depends on a later fact. A period ending at or before its start is refused input. Correcting a period is a `Retract` and a new fact.
- **Periods are read before the fold,** and every one is part of a resume's input (§14.1): there are few, and a new fiscal period is checked against all earlier ones.
- **Elections take effect from a period.**
- **Closing** (`PeriodClose { period }`) freezes a fiscal period's books from the close's `recorded_at` on. `ledger` stores the frozen output and checkpoint beside it (R3); the engine recomputes the same books from the facts. Reopening a period is a `Retract` of its close. A close naming anything but a fiscal period, or a period closed twice, is refused input; one naming a withdrawn period closes nothing (`invalid_close`). **Once a period is closed, every fact needs its `recorded_at`,** or the input is refused.
- **A close freezes everything before its period's end,** not only the period: a late fact in an earlier, open period would change the closed numbers too.
- **A fact is late** when it's recorded after a close and would change something before that close's period's end. That is decided from what the fact changes, and from when:
  - an event: from its own time; a fee paid as part of an exchange or a transfer out, from the event's. An event a reference names (a link, selection, declaration, observation or fee) changes what the books say at that reference and at what else it names, so it's judged from the earliest of those times too, whatever their standing: a deposit completes its link, and the withdrawal it explains stops leaving tracking. A deposit recorded with its link after the close is held with it: one correction of the closed withdrawal;
  - a link, selection, declaration or price observation: from the earliest of its own time and the fold of what it names (where a named fact is carried, from there; an election's fold is its period's start);
  - an election (a method, a reporting currency or a filing book): from its period's start;
  - a retraction: from what withdrawing its target changes (a period: its start). Withdrawing a late fact that isn't carried changes nothing a close froze, so that retraction is never late: a late import is removed without review.
  - an asset's info: from the asset's first use, the earliest fold of a counting fact naming it that isn't held (the book's reporting currency is used by every fact that names an asset). A scale holds for the whole history, so correcting it would change the closed books from there; a new asset first used after the period's end is never late. Its retraction is late alike, so a held correction leaves the old scale in force;
  - an asset alias: from the first use of either asset. It merges their lots for the whole history, so recorded after a close for an asset used before the period's end it's held, and the two stay apart. An asset's first use counts every asset any counting alias may merge it with, held or not, so a scale correction of `BTC` is judged by uses of `XBT` too, and no alias's standing depends on another's;
  - Closes, dismissals, periods, balance snapshots and account infos are never late (a snapshot changes no money, §12, and neither does an account's kind while every kind folds alike, §6). A retraction of a close is how a period reopens. A fiscal period recorded after a close may still raise `overlapping_periods` at itself in the closed books: holding it would hide its own error, and a late fact never changes what the closed books say about another fact.
- **A late fact is held:** computed as if absent, everywhere, with `held_for_review` at its place, until the period reopens or the fact is dismissed. A held retraction doesn't count, so its target still does.
- **Review:** an impact summary (§14.3) right away, and a full diff from a candidate book. If accepted, the candidate becomes the book: the period reopens, the old close is kept as history, and the user can close again. If dismissed, a `Dismiss` fact is recorded.
- **A dismissed event is carried:** folded at the end of every period closed when it was dismissed (after the holding close's, and after any later close recorded before the dismissal), after elections there and before other facts at that time, with `carried_forward`, never before its own time. It keeps its own date: its lots are acquired when it happened, so holding periods and FIFO order stay true. A reporter reads the diagnostic to see that its realization or income belongs to the open period. **A dismissed reference** (a link, selection, declaration, observation, election, asset info, alias or retraction) has nothing to carry and is left out: dismissing a held scale correction and its retraction keeps the old scale for good. A dismissal of a fact no close holds has no effect, so reopening and closing again needs no new dismissals.
- **The closed books never see a carried fact:** a fact folded before its carry time saw it as absent, and still does. A link or a fee connects a carried fact only to facts folded at or after its carry time, the link itself included; otherwise the link is `invalid_link` and the fee `invalid_fee`, as they were. A carried fee naming an earlier event is an expense at the carry time.
- **"As known on date X"** (`known_as_of`, §15): the book computed from facts with `recorded_at ≤ X`, exactly as if the others weren't sent. A close, dismissal or retraction recorded later doesn't count, so what it would hold, carry or withdraw counts as it did then. It explains why a past number changed. Every fact then needs its `recorded_at`. A fact naming one recorded after X (an election before its period, a retraction before its target) is refused like any reference to a missing fact: `ledger` never writes one. A checkpoint records its `known_as_of`, and resumes under no other (§14.1).

## 14. Incremental computation

### 14.1 Checkpoints

```
Checkpoint { engine, book, cut, known_as_of, next position, open nodes and pools, blocked scopes, in transit, balances, assets, facts_hash (chained) }
```

`ledger` stores checkpoints, and the engine stays stateless. The chained hash `h_n = H(h_{n−1}, hash(fact_n))` lets `ledger` detect a stale checkpoint. It's built per book, never across tenants (D12), from the stored fact hashes (D15). Checkpoints are kept periodically, at every period boundary, and after each compute.

- **A checkpoint is a cut in time,** not a count of facts: it holds the state after folding every fact whose **effective time** is at or before `cut`. A fact's effective time is its `occurred_at`, except for a linked `TransferIn` placed after its `TransferOut` (§4), whose effective time is the out's. Effective times are in fold order, so a cut splits the fold in two, and `ledger` deals only in timestamps, never in the engine's order.
- **The cut is the effective time of the last fact folded,** not the `as_of` asked for, so the same facts give the same checkpoint however the computation was split.
- **It holds everything the fold carries forward:** open nodes and pools (exact, with the origins each pool tracks), each scope's balance and what's held (§12), the elections in force, the reporting currency in force (every cost in it is in that currency), blocked scopes, quantity in transit between a linked out and its in, the next fold position (it breaks FIFO ties, §8), and every asset used by the cut, by the name its facts used, with its scale, its first use and the asset it was read as (a resume at another scale, or under other aliases, is refused, and closes judge a later `AssetInfo` or `AssetAlias` by the first use, §13, which a resume no longer sees). It names the engine version and the book; any other engine version or book refuses it. It also names the `known_as_of` it was made under, and any other refuses it: it holds only what was known then, so under another `known_as_of` facts before its cut would count differently. It's derived data (R2), stored by `ledger` as it is; its JSON form is the `json` crate's, not a contract.
- **Resuming needs** the checkpoint plus every fact after the cut, every `PeriodDefinition`, `MethodElection`, `ReportingCurrency` and `FilingElection` (an election written before the cut may take effect after it, and a result lists every period its book files), every `PeriodClose` and `Dismiss` (and the facts dismissed: one may be carried past the cut), every `AssetInfo`, `AssetAlias` and `AccountInfo` (they hold for the whole history), every `TransferLink`, `LotSelect`, `Retract`, `BasisDeclaration`, `PriceObservation` or `Fee` naming one of those, and every fact those name (a link's other side, a selection's spend, a retraction's target, a declaration's intake, an observation's or a fee's event), closed under both. Links, selections, retractions, declarations, observations and fees are read before the fold and may sit on either side of the cut. A retraction that names only a fact folded before the cut has nothing left to change in a resume. Facts given at or before the cut are read only as references, never folded again; sending all facts is also correct. `facts_to_resume` in the core is the executable definition.
- **One checkpoint per computation,** at its end. Period-boundary checkpoints come from computing with `as_of` at the boundary, then resuming.
- **Not yet:** `facts_hash`. It needs each fact's hash, so it arrives with the `c1` encoder and fact hashing (`ledger`'s encoding work). Until then a stale checkpoint is detected only by `ledger`'s own bookkeeping (§14.2).

### 14.2 What triggers what

Let W be the regime's look-ahead window (0 for the core book).

| Change | Resume from |
|---|---|
| append | the latest checkpoint cut **before** (new fact − W): a fact at exactly the cut's time may sort after facts already folded |
| backdated fact, or `Retract` of a fact at X (at whatever time the retraction is written; for a retracted retraction, X is the fact it brings back) | the latest checkpoint cut before X − W |
| a fact named by earlier links, selections or declarations (an out, an in, a spend, an intake arriving after what names it) | the latest checkpoint cut before the earliest of it and the facts naming it, minus W: their diagnostics sit at their own positions |
| a `BasisDeclaration` of an intake at X | the latest checkpoint cut before X − W |
| an election effective at D | the checkpoint before D − W |
| a `PriceObservation` for an event at X | the latest checkpoint cut before X − W |
| a `Fee` naming an event at X | the latest checkpoint cut before X − W |
| a fact a close holds | nothing to fold: the books don't change. Resume from where it sits only to raise `held_for_review` |
| a `Dismiss` of a fact carried to C | the latest checkpoint cut before C − W |
| a `PeriodClose`, or reopening (a `Retract` of a close) | the latest checkpoint cut before the earliest fact it holds or releases, minus W |
| an `AssetInfo` change | from zero, for affected books: a checkpoint at another scale is refused |
| an `AssetAlias` change | from zero, for books using either asset: a checkpoint under other aliases is refused |
| an `AccountInfo` change | nothing to fold: every kind folds alike (§6) |
| a regime or engine version change | from zero. Old checkpoints are invalid |

### 14.3 Components and impact

- **Components** are scopes connected by carry-over links (linked transfers, carry-over exchanges, reorganizations). **The reporting currency isn't treated as a link**, because its results never depend on other assets. A change replays only the affected components. Components are in the first version.
- **Impact** = the number of facts at or after the change point in the affected components, computed using the link structure **after** the change (a new link can merge components). It's a cheap count, available before any computation. It measures the work, not how many results change.

### 14.4 Processing model (in `ledger`, recorded for context)

- Recomputation runs as **background jobs** with real progress and a completion notification. Affected numbers are marked as updating. Jobs have no minimum duration.
- **Queue:** appends and diagnostic fixes are normal priority. Rebuilds go in the regular queue. Our own engine or regime upgrades run at the lowest priority. Jobs for the same book are **coalesced**, and scheduling is **fair across users**.
- **Charging (optional, a product decision):** metered on replayed facts and shown before the user commits, with a free allowance. Recomputation caused by engine or regime upgrades, oracle corrections or auto-accepted facts is never charged. Over the allowance, the change is held, never left silently stale.

### 14.5 The property that proves it

For every book, every history and every split point *k*: `resume(checkpoint_k, facts after k) == full(all facts)`, with the same graph and IDs. This includes changes that are backdated, retracted, or inside a look-ahead window.

## 15. Engine contract (sketch)

```
ComputeRequest {
  book:        { method and reporting currency before any election, regime@version }  // elections are facts
  facts:       [Fact]               // for the requested scopes / components
  scopes:      [Scope]?             // empty = all
  checkpoint:  Checkpoint?          // absent = start from zero (§14.1)
  as_of:       Timestamp?           // fold only facts with an effective time at or before it
  recorded_at: { fact → Timestamp }   // record metadata; needed for every fact once a period is closed (§13)
  known_as_of: Timestamp?           // only facts recorded by then count (§13); every fact then needs recorded_at
  engine:      Version?             // pin, to reproduce a past result
  manifest:    [KindVersion]        // every fact kind version in the input (§3.3)
  output:      summary | full     // full adds the graph; summary is the same result without it
}

ComputeResult {
  status:       computed | unsupported_input   // unsupported_input carries no output (§3.3)
  provenance:   { engine, regime, reporting currency, method(s), input hash }
  realizations: [ { event, scope, currency, qty, proceeds, basis, gain, edges, flags: incomplete | provisional | override_valued } ]
  income:       [ { event, scope, currency, qty, kind, accrued_at?, value, flags: incomplete | override_valued } ]
  expenses:     [ { event, scope, currency, qty, kind: fee | funding | interest | futures_pnl | other | slash, cost, flags: incomplete } ]
  open:         [ open nodes and pools per scope, each with its currency ]
  reconciliation: [ { snapshot, scope, observed, computed, difference, status: matched | differs | conflicting } ]   // §12
  filing:       [ PeriodId ]                   // the fiscal periods this book is elected to file (§10.2)
  aliases:      [ { asset, alias_of } ]        // the aliases applied, each to its last target (§5)
  graph:        { nodes, flows, restated }   // output = full: what this computation's facts made (§7.4)
  diagnostics:  [ ... ]
  checkpoint:   Checkpoint
}
```

Periods aren't an engine concept beyond `as_of` and time ranges. The reporter groups results by period.

**Refused input.** Besides `unsupported_input` (§3.3), the engine refuses as a whole, with every problem listed, input it can't fold: a regime it doesn't have, a reporting currency without a scale, duplicate fact IDs, a fact naming an asset with no scale, two counting `AssetInfo` facts for one asset or `AccountInfo` facts for one account (§5, §6), an asset aliased to itself or to two targets, aliases in a cycle (§5), a checkpoint holding an asset at another scale than its `AssetInfo` gives or under another alias, a wrap or migration whose give and get are the same asset, aliases applied (carrying basis from a scope into itself has no meaning), a quantity with more significant decimals than its asset's scale (§5; trailing zeros beyond the scale are accepted, since the value is still exact), a period that ends at or before its start, an opening balance acquired after it holds (§9.1), a price of an asset in itself (§9.2), a method election that names no fiscal period or shares its target and start with another (§8.3), a reporting-currency election that names no fiscal period, a currency without a scale, or shares its start with another, a filing election that names no fiscal period or shares it with another (§10), a counting retraction naming an ID never recorded, or retractions in a cycle (§3.4), a fact without `recorded_at` when `known_as_of` is given, or a checkpoint made under another `known_as_of` (§13). These rules apply only to facts that count: a withdrawn fact is never checked. `ledger` validates the same rules when facts are written, so a refusal means a bug or a scale change.

## 16. Output and rounding

- **Every money value** is returned both exact (a ratio or a full-precision string) and rounded to its currency's minor unit: the reporting currency in force at its event, which it names (§10.1).
- **gain = rounded proceeds − rounded basis.** The gain is never rounded on its own.
- **Split amounts** (e.g. per-edge basis) are allocated by largest remainder, ties broken by node ID, so they sum exactly to the rounded total. The graph's costs aren't split amounts of one total: each is rounded on its own (§7.4).
- **Report totals** are the sum of rounded rows, with the exact total also given. A regime can override this.
- **Rounding mode and decimal places** are regime parameters. The neutral regime rounds **half to even**, to the reporting currency's scale.
- **The exact value** is a decimal when it terminates, otherwise a reduced fraction (`250000/31`: a cost converted at an inverted price; a share of a cost always terminates, §5). The output gives it beside the rounded value only when they differ.
- **Unrealized P&L** (market value − basis of open nodes) belongs to the reporter, using `PriceObservation` facts.

## 17. Deployment shape

- **A stateless service** in Rust (`backend/cost-basis/`). Its core is a pure library, with the service as a thin layer around it (a WASM build remains possible).
- **Reachable only through the bus:** it consumes `BookInputReady` and publishes `BookComputed`, with input and output passed by reference. There's no synchronous endpoint. See [`architecture.md`](architecture.md) §7.
- **`ledger`** owns storage, facts, checkpoints and jobs. Wherever this spec says "the edge" or "the caller", it means `ledger`.
- **Every released engine artifact is kept** (R3).

## 18. Out of scope for the first version (designed to be added)

- **Margin:** liabilities (`Borrow`, `Repay`), interest, explicit shorts with `side: short`, all in `margin` accounts.
- **Derivatives:** a position-ledger module sharing the engine's infrastructure, which emits cash flows into the collateral asset. **Before that:** futures realized P&L, funding and fees are imported as `Income`/`Expense` facts on the collateral.
- **Regime-specific rules:** wash sales, UK matching, boot recognition, derivative mark-to-market.
- **Smart Spec ID** (proposes selections), and auto-matching of transfer links (proposes links).
- **Periodic average cost.**
- **DeFi beyond wrapping** (LP tokens, lending, vault shares): expected to fit `Exchange.kind` with carry-over. Unverified.

## 19. Decisions log

| # | Decision | Why | Rejected alternatives |
|---|---|---|---|
| 1 | Persist facts only; everything else is derived | one source of truth; a method change or correction is just a recompute | storing lots or gains (they go stale on backdated edits) |
| 2 | One `Exchange` fact per fill | buy, sell, swap and FX are the same operation; per-fill gives determinism and Spec ID granularity | separate Buy/Sell/Swap facts; aggregated orders |
| 3 | The reporting currency has lots | one code path, cash balances, cheap currency switching; its gain is 0 by construction | special-casing the reporting currency |
| 4 | Nodes spent whole once, remainders `origin@event` | append-only graph, a trivial invariant, the checkpoint is the open set | lots with a mutable remaining quantity |
| 5 | Method = matcher + coster | AVG fits honestly; holding period under AVG is separable | AVG as proportional consumption of every lot (churn, invented detail) |
| 6 | AVG as a pool state chain | append-only, explainable, a two-number checkpoint | a single mutable pool node |
| 7 | Spec ID has no fallback | the engine can't know the user's intent; suggestions are Smart Spec ID's job | falling back to FIFO |
| 8 | Spending ≠ disposal | transfers, wraps and reorganizations spend without realizing | treating every spend as a sale |
| 9 | Overspend → shortfall node with unknown basis | keeps later results computed without inventing a basis | halting the scope (too strict); negative holdings (silently matches later buys) |
| 10 | Books instead of regime overrides | each book is self-consistent and can be compared; regime bugs can't corrupt the core | regime as a post-processor (can't change the graph); regime overriding the core |
| 11 | Per-event planners returning validated plans | rules can't all be predicted; the core still enforces invariants | a closed set of hooks |
| 12 | The engine is asset-, market- and source-agnostic | one mechanism for stocks and crypto; specifics live in regimes and ingestion | asset-class logic in the core |
| 13 | `Reorganization` unifies split, merger, migration, spin-off | the same mechanics: spend, emit, divide basis | separate fact types per action |
| 14 | No floating point; base units internally; exact ratios | exactness, determinism across platforms, very-long-decimal tokens | `double` / `long double` (inexact, platform-dependent) |
| 15 | Facts store decimal strings, not base units | an asset's scale can be corrected without rewriting facts | base-unit integers in storage |
| 16 | Late changes to closed periods are held for review | numbers the user approved never change without their action | auto-apply; reject |
| 17 | Causality over timestamps for linked pairs | sources' clocks differ | strict timestamp order |
| 18 | Components in the first version, with the reporting currency excluded as a link | limits replay; makes impact measurable | whole-book replay only |
| 19 | Unified accounts are split virtually in ingestion | the engine sees only spot/margin/futures | a `unified` kind in the engine |
| 20 | Rounding only at output; report totals = Σ rounded rows | exact invariants; reports visibly add up | rounding inside the graph |
| 21 | Append-only within a tenant's existence; account deletion removes the owner's tenant | privacy law gives users a right to deletion; a deleted account removes no fact from the middle of a live history | facts kept forever; anonymizing instead of deleting (transaction histories are too distinctive to anonymize reliably) |
| 22 | Hard delete in live systems, plus crypto-shredding, plus bounded backup retention | live deletion is immediate; key destruction covers copies we can't edit; expiry removes even the ciphertext | hard delete only (backups keep readable data); crypto-shredding only (no explicit legal guarantee; a key restored from a backup would undo it) |
| 23 | Deletion is all or nothing; disconnecting stops syncing and deletes credentials | simple for users to understand and to build; credentials are pure risk once syncing stops | deleting data per account; keeping credentials after a disconnect |
| 24 | A grace period with the account frozen; restoring needs a manual reconnect | protects against accidents and compromised accounts; nothing changes while the user decides | immediate deletion only; syncing during the grace period |
| 25 | Partition by tenant, with the user ID separate | sharing, households, accountants and support grants later become additive (grants), with no data migration | partitioning by the logged-in user's ID |
| 26 | Crypto agility: algorithm-tagged hashes, versioned ID derivation, 256-bit symmetric keys (D18) | changing a hash or the canonical encoding later must not break closes, chains or deduplication; quantum attacks only halve symmetric strength, and nothing stored depends on public-key cryptography | bare hash values (a change means rehashing everything, and frozen closes can't be re-verified); AES-128 |
| 27 | Node IDs stored as `{origin, event}`, displayed as `origin@event` | fact IDs are opaque and may contain `@` | storing and parsing the `origin@event` string |
| 28 | Canonical encoding: a strict RFC 8785 (JCS) profile with no numbers or nulls, ASCII keys and fixed timestamps; SHA-256 with domain separation | readable (a mismatch can be inspected by eye), libraries in every language, and the profile removes JCS's hard part (number formatting); SHA-256 is everywhere and safe against quantum attacks | deterministic CBOR (binary, weaker library support, nothing else uses CBOR); a custom form (we'd own the whole spec); BLAKE3 (faster, but hashing isn't the bottleneck) |
| 29 | A fact's hash covers what happened, not `recorded_at`, the actor or storage metadata | re-recording or re-entering the same fact keeps its hash, and metadata corrections don't break chains | hashing everything as a tamper seal over metadata |
| 30 | Fact schemas in JSON Schema; facts stored as their canonical bytes | one representation for schema, storage and hashing; nothing is re-encoded, so hashes can't drift | Protobuf (proto3 presence can't tell absent from default, a second representation to map to `c1`, and re-encoding by an older reader drops unknown fields and breaks the hash); JSON Type Definition (its code generator is barely maintained) |
| 31 | Per-kind schema versions | changing one fact kind doesn't bump the rest | one global schema version |
| 32 | Kind versions record their arrival release; readers first, writers one release later, enforced in writers' code; a strict engine as backstop | the engine deploys separately, so skew is real; this rules it out by construction instead of by deployment discipline (adapted from flagwise's open enums) | relying on deployment order alone; a runtime capabilities event (kept in reserve); computing partial results around unknown facts |
| 33 | Node IDs are unique within a scope; carried parts of one origin arriving together merge into one node (§7.3) | `{origin, event}` collides when one event leaves a remainder and carries the same origin elsewhere (a partial wrap), or carries two nodes of one origin into one scope; same-origin parts share date and unit cost, so merging loses nothing | globally unique `{origin, event}` (provably collides); a counter or part index in the ID (unstable when facts change) |
| 34 | Plans route every consumed part to exactly one destination (a disposal's basis, a deduction from proceeds, created nodes, a transfer in transit, or out of tracking), and the core computes every cost | conservation of quantity and cost holds by construction for any planner, including regimes'; the core never trusts a planner's arithmetic | planners computing costs (each regime re-implements, and can break, conservation); checking conservation after the fact |
| 35 | Neutral fees are capitalized into what the fill acquires, else deducted from proceeds, else an expense (§9) | needs no price for the fee asset, conserves cost, and keeps the reporting currency's gain at exactly 0 | realizing the fee asset at fair value (needs a price per fee; a regime choice); always deducting from proceeds (a buy with the reporting currency would show a non-zero gain on it) |
| 36 | A linked transfer arriving short carries all its basis; arriving long, the excess has unknown basis (§9) | the shortfall in transit is a network fee, part of the cost of what arrived; extra quantity with no known source must not get an invented basis | treating the difference as a disposal; spreading basis over the excess |
| 37 | The neutral regime rounds half to even | unbiased over many rows; regimes override it | half up (biased); truncation |
| 38 | Quantities with more decimals than their asset's scale make the whole input refused | quantity flow can't be represented exactly, and partial results from input the engine can't represent are never produced (§3.3) | rounding the quantity (invents a difference); a per-fact diagnostic (the scope's quantity flow would be unknown anyway) |
| 39 | Spec ID needs a selection for every spend that has a choice, not only disposals | transfers, wraps and fees decide which lots move, and so later gains; the convenience of not writing selections belongs in auto-accept rules that write facts, where it's visible and retractable | selections for disposals only, with FIFO for other spends (a hidden fallback that silently decides what moves between accounts) |
| 40 | In Spec ID books the reporting currency goes FIFO when it has no selection, and an invalid selection there warns instead of blocking | no value can depend on which reporting-currency lots are spent (basis = quantity, gain = 0), so requiring a choice would only block every purchase; a property test checks the claim | requiring selections for it too (a selection for every purchase, or a blocked book) |
| 41 | `LotSelect` names a spend and gives entries per asset; two for one spend conflict | one fact can spend from two scopes, and one origin can exist in two assets; "latest wins" would need an order over selections that `Retract` gives explicitly | origin-only entries (ambiguous after a wrap or with a third-asset fee); one selection per scope (more facts for one choice); the latest selection winning |
| 42 | No selection is needed when the spend takes everything open or one origin holds it all | there's nothing to choose, so a selection would only be noise; the same rule decides when HIFO needs known costs | requiring a selection whenever lots are spent |
| 43 | A checkpoint is a cut in time over effective times, not a fact count or position | `ledger` can select facts by timestamp without knowing the engine's order (§4: callers never sort); a linked in placed after its out falls on the right side | a count of folded facts (the caller would need the engine's order); the last folded fact's key (the same, plus causality reordering) |
| 44 | The cut is the last folded fact's effective time, not `as_of` | the same facts give the same checkpoint however a computation was split, so resume = full holds for checkpoints too | cutting at `as_of` (equally valid, but two splits of one history would give two checkpoints) |
| 45 | Resume input is the facts after the cut plus the links and selections naming them and what those name; earlier facts given are references only | links and selections are read before the fold and can sit on either side of a cut; this keeps resume I/O proportional to what changed, while sending everything stays correct | folding only what's given (misses links and selections across the cut); carrying unresolved links in the checkpoint (unbounded state) |
| 46 | A link's or selection's diagnostics stay at its own position; `ledger` resumes from the earliest of a new fact and what names it | a diagnostic's place in the output doesn't depend on later facts, and the trigger rule is a cheap reference lookup | moving them to their target's position (an attachment with no target would have no position) |
| 47 | `facts_hash` waits for fact hashing | it needs each fact's hash, which needs the `c1` encoder; adding SHA-256 and an encoder to the engine now, or trusting caller-supplied hashes, would decide `ledger`'s design early | computing it now from caller-supplied hashes |
| 48 | Periods are UTC instants with no time zone in the fact or the engine | a fiscal year is defined in local time, but converting once when the fact is written makes the period exactly its two instants: no time-zone database in the core (it would break purity), and no result that changes when a government changes its rules | local dates plus `tz` interpreted by the engine (non-deterministic across tz-database versions); keeping `tz` as an unread label (it can contradict the instants, and nothing checks it) |
| 49 | A period is named by its fact ID; no separate `id` or display name | R1: references point at facts. A name is presentation, which belongs to `ledger` and the UI | an `id` field (a second identity to keep unique); a `name` field (the engine would never read it) |
| 50 | Overlapping fiscal periods are a diagnostic at the later one, not a refusal | a correction (retract one, add another) can pass through an overlap; raising it only at the later one keeps every diagnostic independent of later facts, so resume = full holds | refusing the input (one bad period would stop every computation); raising it at both (the earlier one's output would change when the later one arrives) |
| 51 | An AVG pool tracks its origins oldest first, and that is the neutral AVG → lot-based split | it keeps origins and dates through transfers and wraps between scopes with different methods, needs no rounding, and stays small; cost still comes only from the average | proportional shrinking (a rounding allocation per spend, fragments that never go away); untracked pools (no split by origin possible; a transfer out of a pool would invent a new origin) |
| 52 | An election covers `account?` and `asset?`, and the most specific wins: account and asset, asset, account, book | one exchange can be AVG while the rest is FIFO; method rules usually follow the asset; one fixed precedence means no conflict between overlapping targets | whole book only (too coarse); per asset only; account above asset; the latest election wins (a broad election would silently undo a narrow one, or the reverse, depending on dates) |
| 53 | An election takes effect at a fiscal period's start, sorting before every fact at that instant; its `occurred_at` is when it was written | facts at the boundary belong to the new period and so to the new method; writing an election ahead of time is normal | `occurred_at` as the effective time (it would conflate writing with effect); custom periods (method changes follow fiscal years; allowing them later is a loosening) |
| 54 | Two elections for one target at one time, or one naming no fiscal period, are refused input | any result would use a method nobody chose; elections are rare and `ledger` can reject them at write time | a diagnostic that blocks the covered scopes (blocking a target covering scopes not yet created needs extra state) |
| 55 | `book.method` is the method before any election; what-ifs omit the election facts | no override flag to keep in step with the facts; the caller already chooses which facts to send | an `override` field in the book |
| 56 | Retracting a retraction brings its fact back; a cycle is refused unless a counting retraction outside it decides it | undo is needed anyway (reopening a period is a retraction of its close, §13), and re-entering a fact under a new ID would rename every node it created | refusing retractions of retractions; the latest retraction winning (needs an order over retractions, which naming one gives explicitly) |
| 57 | A withdrawn fact is withdrawn at every time; a retraction isn't folded, and its `occurred_at` is when it was written | a correction says the fact was never true, not that it stopped being true; the time something was learned is `recorded_at`'s job (`known_as_of`, §15); withdrawal = leaving out is then exact, and provable | withdrawal from the retraction's `occurred_at` (an error the user removed would stay in every earlier `as_of`, and time would mean two things) |
| 58 | Withdrawn facts aren't checked | in an append-only history, withdrawing is the only way to remove a fact; if it were still checked, a fact the engine refuses would refuse every computation forever | checking every fact; a separate "quarantine" kind |
| 59 | What names a withdrawn fact finds it absent; an election on a withdrawn period is inert, with `invalid_election` | the same rule as links and selections; a correction made in steps never stops the book | refusing the input (one withdrawal stops every number until its dependents are also corrected); withdrawing dependents automatically (implicit, and it hides what changed) |
| 60 | A counting retraction naming an ID never recorded is refused input | such an ID is a bug, and `ledger` checks it when the retraction is written; a silent no-op would hide a correction that never happened; a typo is fixed by retracting the retraction | ignoring it; a diagnostic (there's nothing in the books to attach it to) |
| 61 | An `OpeningBalance` holds at its `occurred_at`; the sketch's `as_of` is dropped | a fact's `occurred_at` is when what it records holds, and a second time could disagree with it; an election is different, since it takes effect at a period it names | `as_of` beside `occurred_at` (two times, one meaning) |
| 62 | One lot per `OpeningBalance`, dated by `acquired_at` (at or before `occurred_at`, else refused) | a real position is several lots with their own dates and costs; FIFO order and holding periods need the acquisition date, not the date the history starts | lots inside one fact (a second shape of the same thing); dating the lot at `occurred_at` (wrong FIFO order and holding period) |
| 63 | A basis, opening or declared, is used only in the reporting currency; another currency is `missing_price`; in the reporting currency none is read | facts don't depend on the book: a EUR basis is right for a EUR book; converting needs a price, which `PriceObservation` will supply; the reporting currency's basis is its quantity by definition (§6) | converting at write time (book-dependent facts); refusing a basis in another currency; reading a basis for the reporting currency (gain would no longer be exactly 0) |
| 64 | A `BasisDeclaration` is read before the fold and holds from the intake on, whenever written | it states what the intake was; everything downstream (transfers, pools, sales) then follows by recomputation, exactly as links and selections do, so resume = full holds and no cost has to be pushed after the fact | effect from the declaration's `occurred_at` (an adjustment event: cost already moved into transfers and pools would need allocating after the fact, and earlier sales would stay incomplete) |
| 65 | A declaration may name only an intake of unknown basis, give a date only where the intake has none, and no later than it; two for one intake conflict and neither is used | a declaration fills a gap, not a second answer for a known cost; one rule for conflicts, as for selections (decision 41) | overriding a known basis (a price correction, `PriceObservation`'s job); the latest declaration winning |
| 66 | The declaration's target field is `intake`, not the sketch's `node_origin` | it names a fact (the intake), not a node; the intake's nodes are its origin | `node_origin` (it reads as a node ID) |
| 67 | Values may be zero; quantities stay positive | a zero basis is real (a gift, some airdrops); a zero quantity is never an event | positive-only values (a zero basis couldn't be stated); zero quantities |
| 68 | The engine reads a `PriceObservation` only for the event it names (`for_event`), never by time | which price applies to an event (which candle, which venue) is a data decision, and the engine never fills gaps (§1): a nearest-earlier rule would silently use a stale price, and a staleness window would be one more book setting | the latest observation at or before the event; the same with a staleness window |
| 69 | Precedence: user, the exchange's own valuation, a venue's price, the oracle; the first rank with any price decides | a user override is a correction and must win; the fill's own record is the event itself, a venue's separate quote is about the market; an oracle is the least specific. The sketch had user, own valuation, oracle: a venue's price sits between | a venue's price above the fill's own valuation; one flat rank with the latest written winning |
| 70 | Within a rank, the received side's price wins over the given side's; differing prices for one side conflict, and no lower rank is used | an oracle pricing both sides of a swap would otherwise always conflict (the spread); what's received is what the new lot's basis is; falling back would hide that the deciding source disagrees with itself, as with links, selections and declarations (decisions 41, 65) | conflicting on any disagreement, both sides included; falling back to the next rank; averaging or the latest |
| 71 | A price is read either way round, never chained | facts don't depend on the book: one EUR/USD observation serves a USD book and a EUR book; chaining needs a choice of path, which would be the engine guessing, and the writer can record the derived price | direct only (book-dependent facts); chaining through a common currency |
| 72 | An observation's time is its `occurred_at` (the sketch's `at` is dropped); who observed it is `observer` | one time, one meaning, as for opening balances (decision 61); `source` is already every fact's own field (where the fact came from) | `at` beside `occurred_at`; reusing `source` |
| 73 | `invalid_price` only for an absent event or a kind no book prices; a price the book doesn't need is ignored silently | whether a price is needed depends on the book (its reporting currency), so a diagnostic would differ between books for the same facts, as for declarations of reporting-currency intakes (§9.1) | `invalid_price` whenever unused |
| 74 | A price never supplies an unknown basis; it converts a stated one | a basis is what was paid, a price is what the market said; filling an unknown basis with market value is a guess the engine never makes (§1). A user who means market value declares it | using the market value for an intake with no basis |
| 75 | `override_valued` marks a realization whose exchange a user's override valued; conversions aren't flagged | the flag says a person replaced the market's or the event's own number for this disposal; a conversion rate isn't a valuation of the disposal | flagging every value a user price touched |
| 76 | A `Fee` naming an exchange or a transfer out is paid as part of it, at its position; any other is an expense at its own time | sources export fees inline or as separate rows (Kraken's ledger): the same fee must give the same basis either way, which a property proves; read before the fold like links, so it holds whenever written | every `Fee` an expense (inline and separate fees would give different bases); paying it at its own time into its event (cost would need moving after the fact) |
| 77 | Fees joined to one event are summed per scope with its own fee; several don't conflict | fees add up, they aren't alternative answers (unlike selections or declarations, decisions 41, 65) | a conflict; one fee per event |
| 78 | A fee for a linked transfer out is capitalized across what arrives, by arriving quantity, and moves no quantity; in the reporting currency it's an expense | a withdrawal fee is part of the cost of what arrives, like a network fee (decision 36); keeping the transfer's quantities as the facts say keeps its origin split unchanged | treating a fee in the same asset as extra quantity sent (it would move origins between arriving nodes); an expense for every transfer fee |
| 79 | A `Fee` naming another kind is an expense with no diagnostic; naming an absent fact is `invalid_fee` and still an expense | a deposit or income fee is real and nothing carries it; for an absent event the asset still left, so the quantity flow is known (§11's blocking principle) | ignoring an invalid fee (the balance would be wrong); refusing the input |
| 80 | An `expenses` output: cost that left tracking as an expense, one entry per event and scope | reporters need fees for deductions, and cost that vanished unreported broke `open + realized = what came in`; it covers what a fill's fee took when it took all that arrived (lost silently before) and a reporting-currency transfer's part that didn't arrive (left tracking before) | not reporting expenses; listing them as realizations (they aren't disposals in the neutral book); counting dangling outs as expenses (the asset left, it wasn't consumed) |
| 81 | An income's time is its `occurred_at` (when received); the sketch's `received_at` is dropped; `accrued_at` is kept for regimes | one time, one meaning (decisions 61, 72); accrual vs receipt is a regime's question | `received_at` beside `occurred_at`; dropping `accrued_at` (regimes taxing on accrual would need a new version) |
| 82 | Income kinds are a closed set in `income/1`: staking, interest, airdrop, mining, fork, futures_pnl, other | regimes branch on the kind and need to know every value; `other` covers the rest, and a new kind is `income/2` | free text (regimes can't rely on it); no kind |
| 83 | Income is valued like an exchange with one side; without a price it's `missing_price`, not `unknown_basis`; it's recognized even in a blocked scope | the gap is a price, fixed by an observation, not a basis a declaration fills; the income is known even when the scope's holdings aren't | zero basis for airdrops and forks in the neutral book (a regime's choice); dropping the income in a blocked scope |
| 84 | An `Expense` spends lots and its cost is an expense of its kind, in any asset; no gain is realized | the spec has it as an outflow that isn't a disposal, and the neutral book treats fees the same way (§9 notes): one rule for every payment; the tax treatment of paying in a crypto asset differs by jurisdiction, which is a regime's call | a disposal at fair value (every expense in a non-reporting asset would need a price, and the neutral book would hold a tax opinion) |
| 85 | A `Slash` is a disposal at proceeds 0: its basis is a realized loss with each lot's edges; in the reporting currency it's an expense | tokens lost to the protocol buy nothing, so it isn't a payment; as a disposal, the loss and the lots' dates reach regimes and reporters, which can disallow or reclassify it | an expense (the loss would never show in realized P&L, and lot dates would be lost); leaving tracking (the loss would vanish) |
| 86 | Expense kinds are a closed set in `expense/1` (funding, interest, futures_pnl, other); the output's `kind` adds `fee` and `slash` | regimes branch on them like income kinds (decision 82); fees and slashes have their own facts, so `expense/1` can't claim them | free text; a `fee` kind on `expense/1` (two ways to record one fee) |
| 87 | `period_close/1` is `{ period }`; `ledger` stores the frozen output and checkpoint beside it | a fact's schema is frozen and its bytes hashed, while the output and checkpoint formats aren't contracts (§14.1); the engine recomputes the closed books from the facts anyway (R3 holds: ledger keeps them) | the sketch's close embedding `frozen_output`, `checkpoint` and `facts_hash` (the output format would be frozen into a fact kind) |
| 88 | A close has no book: it closes the period in every book | elections are facts without a book too; a closed period is the user's statement about the history | a book per close (closing one book's period while another's numbers keep changing from the same facts) |
| 89 | What a close holds is judged by `recorded_at`, which the engine now takes for every fact once a period is closed; missing it is refused | lateness is about when the system learned a fact (D7), which only `recorded_at` says; a fact without it can't be judged | `occurred_at` of the close (says nothing about the late fact); guessing a missing `recorded_at` |
| 90 | A close freezes everything before its period's end, not only inside it | a late fact before the period changes the closed numbers through the lots it feeds | holding only facts inside `[start, end)` (an earlier late fact would change closed books silently) |
| 91 | A dismissed event is carried to the end of the periods closed when it was dismissed, keeping its own date; a dismissed reference is left out | the approved books stay, and the open books match reality (a late buy is held later, a late sale realizes in the open period, as many regimes report corrections); the true date keeps holding periods and FIFO right; a reference changes no quantity, so there's nothing to carry | leaving a dismissed fact out for good (later books miss real holdings and fail reconciliation); carrying with the carry time as its date; carrying only to the holding close's end (it would reach a period closed later) |
| 92 | A late retraction of a held fact is never held | the closed books never had the fact, so withdrawing it changes nothing they froze; otherwise a wrong late import could never be removed, only dismissed into the books | holding every late retraction |
| 93 | A carried fact connects (links, fees) only to facts folded at or after its carry time, the link included; selections, declarations and observations read it normally | anything the closed books folded saw it as absent, and must still; a selection, declaration or observation is read only at its target's fold, after the carry time | severing every reference to it (a selection written for it could never apply); letting links and fees reach into closed books |
| 94 | A reporting-currency change converts every open cost at one rate, at the switch, and keeps every node; regimes override | one rate needs one price and conserves cost exactly in the new unit; it's how a change of functional currency is translated (IAS 21); closed periods stay in the old currency | restating each lot at its acquisition rate (a price per open lot, and lots carried through swaps mix rates); a deemed sale and rebuy at the switch (realizes gains nobody made: a regime's rule, like a departure tax); recomputing the whole history in the new currency (changes closed books) |
| 95 | The new currency's own holdings are realized at the switch in the old currency, and reopened at their quantity, one node per origin named by the election | its basis must be its quantity (§6), so the old cost can't carry into it; the difference is a gain or loss on holding a foreign currency, made before the switch, and a realization shows it with the lots' dates | carrying the old cost (a non-zero gain on the reporting currency later); dropping the difference (a real gain or loss would vanish, and cost wouldn't be conserved); an expense (it can be a gain) |
| 96 | The switch's rate is a `PriceObservation` naming the election; without one, every converted cost is unknown (`missing_price`, only when something is held) | prices are observations, with observers and ranks (§9.2), never fields of other facts; an unknown rate is honest, and an empty pool or the new currency's own holdings stay known | a rate field in the election (a second way to state a price, without ranks); refusing the input (one missing price stops every number); a rate of 1 |
| 97 | Every money entry names its currency: the reporting currency in force at its event; open holdings, the one at the end | after a switch, one result holds two currencies, and an entry must be readable on its own | one currency per result (a switch would restate closed periods); naming it only when it differs from the book's (a reader needs the book to read an entry) |
| 98 | Money in transit at a switch converts too; in the new currency it's realized like a holding, with a `transit` edge per origin | what's on its way is held, and arrives in the new book: unconverted, it would arrive in the wrong unit | converting it at arrival (a later rate, or none); realizing the new currency's difference at arrival (a gain on the reporting currency) |
| 99 | A filing election is checked and reported: one per fiscal period, a result lists the periods its book files; a regime the engine doesn't have is accepted; after a close it's held like an election | the rules (fiscal period, one per period, late after a close) belong where elections are judged; another regime's election is for another book | accepting and ignoring it (the rules would live outside the engine); refusing an unknown regime (the facts are shared by every book) |
| 100 | An observation naming an election is judged late from the election's fold, its period's start | it changes the books there, whenever it was written | its target's `occurred_at` (a rate written in an open period for a closed period's switch would change closed books) |
| 101 | A rebase rescales the scope's lots in proportion, keeping cost and dates, with no income and no realization; where it can't rescale it's a transfer no link explains | the holder's share of the supply is unchanged, so neither a gain nor income was made; rescaling keeps every origin's date for FIFO and holding periods, like a carry-over exchange | an intake at zero basis or fair value for more and a loss for less (the spec's sketch: income nobody received, and a shrink would realize losses that reverse at the next growth); one lot of the rebase for the difference (dates lost) |
| 102 | A negative adjustment leaves tracking, spent by the method; a positive one is an intake of unknown basis, declarable | an unexplained difference has no known cause, so it's neither a sale nor a gift: exactly a transfer no link explains, which the engine already handles, declarations included | a disposal at zero (a loss nobody proved); spending without a method (Spec ID couldn't choose) |
| 103 | A reorganization's output is rounded down to whole base units per scope, split across origins by largest remainder, with all the basis going into what's issued and a `fractional_output` warning | cash in lieu is its own exchange (the spec), so the fraction's basis follows the shares until it's sold; a warning shows where a cash-in-lieu fact is expected | refusing a ratio that doesn't divide (real splits don't); rounding per origin (loses more units); a fractional node (base units are the smallest unit) |
| 104 | Cash in a reorganization (boot, and an output in the reporting currency) is a partial disposal: its basis fraction is realized against its value, priced like an exchange | the holder received money for part of the position; its basis fraction is what was given up for it, and a reporting-currency node's cost must be its quantity | carrying basis into the cash (impossible: its cost is its quantity); recording boot as a separate exchange (the shares it gives up don't exist apart from the reorganization) |
| 105 | Basis fractions are all given and sum exactly to 1, or none is (every output's cost unknown); anything between is refused input | a partial set has no exact meaning, and filling the rest in would be the engine guessing; an issuer that hasn't announced fractions yet is common, and the quantities still follow | defaulting missing fractions to an equal split or by market value (a guess); refusing an action with no fractions (the quantity flow is known) |
| 106 | The share of an output that issues nothing goes to the others by fraction, and a part into a blocked scope leaves tracking | cost is conserved where it can be; a blocked scope shows nothing, as everywhere | losing the share (cost vanishes for no reason); refusing the fact (a small holding times a small ratio is ordinary) |
| 107 | A snapshot is compared with the balance the facts state, signed, not with the open lots | a shortfall leaves no lots, so open lots can't show what's missing; the facts' balance keeps it, is the same in every book and method, and is known in a blocked scope, so reconciliation needs no lots | the open lots (a missing import and a true zero would look alike; blocked scopes couldn't be compared) |
| 108 | What's held is tracked beside the balance, never below zero, and it's what a reorganization replaces in the balance | it equals every method's open quantity where nothing is blocked, so the balance stays the same in every book and agrees with the fold's lots; a reorganization acts on holdings, not on what's missing | the fold's open lots (they don't move in a blocked scope, so Spec ID and FIFO would get different balances); the signed balance (after a shortfall and a later purchase it would issue less than the lots hold) |
| 109 | The result lists every snapshot under `reconciliation` (observed, computed, signed difference, status), and one that differs also raises `unexplained_balance_change` | the reconciler needs the signed difference to propose an `Adjustment` or a missing import; a diagnostic carries only the size | a diagnostic only (the direction would be lost or recomputed outside the engine) |
| 110 | `balance_snapshot/1` covers one scope; account groups are a later version | groups aren't designed yet, and a published version never changes | an optional group field in `/1` (its shape would be fixed before groups are designed) |
| 111 | Snapshots of one scope at one time that disagree are conflicting, and none is compared; snapshots that agree are each compared | the engine can't tell which source is right, and guessing would hide that the sources disagree | the latest by `source_sequence` or ID (an arbitrary winner); comparing each (a difference that's really a disagreement between sources) |
| 112 | A snapshot is never held by a close, and takes no fold position | it changes no money, so the closed books stay as they were; what it tells about them is worth seeing; a position would change later FIFO ties for no reason | holding late snapshots (a reconciliation of a closed period could never be seen) |
| 113 | Scales come only from `asset_info/1` facts; the request's asset list is gone | one source for one number, as the spec always had it (decision 15: a scale is corrected without rewriting facts); the vectors' `assets` was a stand-in | the facts with the request as a fallback (two sources of truth for one number); scales in the request and attributes in the fact (contradicts the spec and decision 15) |
| 114 | One `AssetInfo` per asset and one `AccountInfo` per account, each for the whole history; `occurred_at` is when it was written; a correction is a retraction and a new one | a scale is what the asset's base unit is, not an event; an asset whose unit really changes is a `Reorganization`, which already rescales lots | infos effective from `occurred_at` (lots held across a change would need rescaling: a reorganization inside metadata, and `as_of` could leave an asset with no scale) |
| 115 | An account's kind is checked and kept, but every kind folds as spot; an account without an `AccountInfo` is spot, in no group | margin and derivatives aren't built (§18); folding margin as spot shows a missing liability as a shortfall, which is honest, and the margin rules arrive as an engine version; most accounts are spot, so nothing is required of them | refusing margin accounts until margin exists (users who hold one couldn't compute anything); restricting futures accounts to income, expenses, fees and transfers (decides derivatives before they're designed); requiring an `AccountInfo` for every account (every history and import pays for a default) |
| 116 | An `AssetInfo` recorded after a close is late from the asset's first use, and so is the retraction of the one it replaces; the checkpoint records each asset's first use | a scale change re-renders every quantity and changes base-unit splits, so applied to a closed period it would change closed books; holding both keeps the old scale in force until the period reopens or both are dismissed; a new asset first used later is never late; a resume no longer sees the facts before its cut, so the first use travels in the checkpoint | never late (the closed books, and `ledger`'s frozen output, would silently change); refused until reopened (asset metadata is global, so one correction would refuse every tenant's book with a close) |
| 117 | An `AccountInfo` is never late | it changes no number while every kind folds alike; holding it would only add reviews of nothing | lateness from its own time, like an event |
| 118 | `attributes` is a map of snake_case names to non-empty strings, left out when empty; `scale` is a decimal integer string from 0 to 99 | a map is canonical under JCS (keys sorted) and closed by its name pattern; one way to say "none"; c1 has no numbers, and 99 decimals is beyond any real asset | an array of name–value pairs (an order to canonicalize); free-form names; an empty map allowed (two ways to say none) |
| 119 | An alias holds for the whole history; its `occurred_at` is when it was written | an alias says two names were always one asset: a correction of identity, like a scale; a change at a time is already a `Reorganization` or a migrating `Exchange` | an alias from `occurred_at` on (a merge event: the two scopes' lots would merge at a time, which is a reorganization under another name) |
| 120 | Facts are read through the aliases before validation, and results name only the last target, with the aliases applied listed | the fold, planners and output then never see two names, so no rule needs to know about aliases; the list lets a reader trace `XBT` to `BTC` | keeping each entry's original name beside the target (every output entry would carry two assets, and one scope two names) |
| 121 | Chains resolve through; a self-alias, a second target and a cycle are refused | a catalogue renaming a target (`BTC` → `btc-1`) shouldn't need every alias of it rewritten; a second target or a cycle has no one answer | refusing chains (each rename would retract and rewrite every alias of the old target); the first or least target winning (an arbitrary merge) |
| 122 | An aliased asset's own `AssetInfo` is never read | an importer often writes an info for the name it saw before the alias is known; refusing it would force a retraction for nothing, and the target's scale governs every quantity anyway: one too precise for it is refused | refusing it (a retraction for nothing); requiring it to agree with the target's (refuses the whole input over metadata that's never used) |
| 123 | A fact that names one asset twice once aliases are applied is refused, and says so | the rules against a wrap into its own asset, a price of an asset in itself and a reorganization issuing its own asset have one reason, whatever the names; the message says the alias made it so, and the user retracts the fact or the alias | leaving it out with a diagnostic (facts would silently drop from the numbers) |
| 124 | An alias recorded after a close is late from the first use of either asset; first uses are taken over every asset a counting alias may merge, held or not | merging changes both assets' lots (FIFO order, pools) from the first use of either; components from every counting alias keep the review from depending on its own outcome, and a scale correction is judged by every name of its asset. This can hold an alias that, with another alias held, would have changed nothing closed: holding too much is reviewed, holding too little changes closed books | never late (closed books would change); components from the aliases in force (an alias's lateness would depend on other aliases' lateness, a fixpoint for no real gain) |
| 125 | The graph a result carries is the part its computation's facts made; nodes are written once | a resume's graph appended to the earlier pieces is then the full run's, so §14.5 covers the graph too, and the checkpoint stays the open set (decision 4) | the whole graph from zero in every result (a resume can't produce it without carrying the graph in the checkpoint, which grows without bound) |
| 126 | A flow carries its quantity once, with the destinations that share its cost | a reorganization gives every output a fraction of the cost of the same units, and a fee's cost is spread over several nodes: quantity adds up over a node's flows and cost over each list, exactly, in every case | one flow per destination, each with a quantity (a reorganization would repeat the whole quantity per output, so quantities wouldn't add up to the node's); apportioning the quantity by cost fraction (a quantity that never moved) |
| 127 | A change of reporting currency emits restatements: holding, new cost, new currency | §10.1 keeps every converted holding's ID, and today's open IDs; a node in the graph is still written once | a new ID `origin@switch` for every converted node, with a flow from the old one (changes §10.1 and every open ID after a switch, existing vectors included) |
| 128 | In an AVG scope, what an event brings in flows straight into the pool state it leaves; a pool state's parent is the state it replaced, when that held anything | it's what the fold holds: an AVG scope has no lots, and origins still show on whatever is carried out | an intake node first, spent into the pool at once (a node per intake that's never held, and AVG scopes don't keep node IDs unique) |
| 129 | Within one event, the graph is ordered by scope, then holding, with flows from one holding to the same destinations merged | a vector can be written by hand only if the order is a rule, not the order a planner happens to produce | the order of production (undocumentable, and it would change with any planner refactor) |
| 130 | Each graph cost is rounded on its own; exact costs add up | a flow's cost has no single total to allocate against: the node it leaves and the realization it enters would each want the parts to sum to theirs | allocating per spent node (a flow into a realization would then disagree with the realization's edge, which is allocated against its basis) |
| 131 | An output, or the cash, whose basis fraction is 0 takes a share of 0 | the graph shows where every output came from, and §9.7's "an edge per origin" then holds for a cash fraction of 0 too (the fold left it with no edges); no number changes | leaving such an output with no flow (a node carried in from nothing) |
| 132 | A reorganization without fractions shows unknown parts in its flows | nothing divides the cost: showing the equal weights the fold uses internally would publish a split no one made | the internal weights as costs |
| 133 | The graph's rules are checked by `verify`, a public function of the core | `ledger` stores the pieces and can check them before relying on them; the tests check every result with the same code, so the rules are written once | a test-only checker |
| 134 | `known_as_of` leaves out every fact recorded after it, exactly as if it weren't sent; every fact then needs its `recorded_at` | "as known on X" (§13) is then provable: it is sending only those facts (tested on every vector and on random histories). A close, dismissal or retraction recorded later doesn't count, so what it holds, carries or withdraws counts as it did | filtering events only (references recorded later would still apply); treating a fact without `recorded_at` as known (an unknown time can't be judged) |
| 135 | A checkpoint records its `known_as_of`; resuming under another, or none, is refused | it holds only facts known by then: under another, facts before its cut would count differently, and nothing in the checkpoint could tell | `known_as_of` only from zero (every as-known question a full recompute); trusting the caller to match them |
| 136 | As known at X, a fact naming one recorded after X is refused, like any reference to a missing fact | `ledger` never writes one: it checks an election against its period and a retraction against its target when they're written, so such input means a bug | treating such an election as inert (a bug would look like a correction) |
| 137 | An event a reference names is late from the earliest of its own time, the reference's and what else the reference names, whatever their standing | an event changes what the books say at the references naming it: a deposit completes a link, and the closed withdrawal stops leaving tracking. Found by checking closed books against what was known at the close. Ignoring the reference's own standing keeps every event's standing independent of the others' (as with aliases' first use), so a deposit recorded with its link after the close is held with it, as one correction of the closed withdrawal | judging an event by its own time only (a late deposit rewrote what the closed books said about a withdrawal); consulting the reference's standing (standings depending on each other in cycles) |
| 138 | A carried event is folded no earlier than its own time | an event late only through what names it happened after the period's end; folding it at the end would move it before it happened | carrying it to the end like other late events |
| 139 | A fiscal period recorded after a close stays never late; its own `overlapping_periods` may appear in the closed books | it changes no number (its elections are held), and holding it would hide its own error. The line: a late fact never changes what the closed books say about another fact | holding late periods for review |
| 140 | Where the engine divides a cost into parts, each part is rounded half to even to 18 decimals of its currency, and a part that completes the whole takes exactly what's left | exact AVG costs grew about 5.5 bits per fact (§21: at 4,000 trades a 21,916-bit denominator and 21 s; hours at 100k), since each sale multiplies C by (Q−s)/Q and successive Qs share no factors. Rounding the parts bounds every cost; the rest taken exactly keeps conservation exact by construction; 10⁻¹⁸ of a currency unit is far below any minor unit. A versioned engine change | exact ratios (measured unusable); rounding only AVG spends (pools fed from lot scopes still gather denominators); a decimal type throughout (a dependency, and conservation by construction lost); rounding to the minor unit (visible drift) |
| 141 | An event's slices from one AVG pool are divided together, as parts of the pool's whole | a spend crossing several origins is several spends of one pool: divided one by one, the slices that empty it leave dust in an empty pool, where C must be exactly 0 | dividing each origin's spend on its own |
| 142 | Conversions aren't rounded: a switch's rate and an inverted price stay exact | they happen once per event and don't compound per spend, and a switch then converts exactly. An AVG pool fed by many intakes valued through inverted prices still gathers their denominators: unmeasured, left open | rounding every value computed by division (a switch would no longer convert exactly) |
| 143 | Open lots are indexed in FIFO's order (with the node's ID as the last tie-break) and in HIFO's, and an AVG pool's origins in FIFO's order and by origin; a spend reads only what it takes | sorting every open lot on every spend made HIFO quadratic (5,000 trades: 3 s) and FIFO slow with many lots open, and a pool's origins did the same to AVG (§21). Each replacement was checked by a differential test against the implementation it replaced: over 5,000 random histories (closes, elections, switches, corporate actions, `known_as_of`, long and AVG-only ones) and the measured ones gave identical output, byte for byte | keeping vectors and sorting them per spend; caching a sorted order |
| 144 | Look-ahead waits for the first regime with a window | the core book's window is 0 (§14.2), so nothing in the first version uses it; built without a regime, it would guess the shape a regime needs | a test-only regime now |
| 145 | The `exchange` observer is the price of the venue the event happened on; a price from anywhere else, another exchange included, is `oracle` | the ranks separate the event's own market from the market in general, and a writer needs one meaning to choose by; an oracle fed by exchanges would otherwise outrank itself (`architecture.md` §7.1, decision 36) | `exchange` for any price taken from an exchange |

## 20. Open questions

1. ~~The canonical encoding for hashing (D3).~~ Resolved: a strict RFC 8785 profile, `c1`, with SHA-256 (§3.1). Facts are stored as their canonical bytes (§3.2).
2. ~~gRPC or HTTP/JSON for the engine API.~~ Resolved: the engine is reached only through the bus ([`architecture.md`](architecture.md) §3, §7).
3. Periodic average cost: needed, and when?
4. Which regime to build first (a product decision).
5. DeFi positions beyond wrapping.
6. ~~The rate of the fold before arithmetic gets slow, and whether exact ratios hold up for AVG.~~ Resolved: they don't. Divided costs are kept to 18 decimals (§5, decision 140), and the fold is linear in facts for every method (§21).
7. `left_tracking` on a dangling transfer out of the reporting currency (a withdrawal to a bank): the spec raises it like any other, which may be noise for fiat. Keep, lower to info, or drop for the reporting currency?
8. "Later results are provisional" after a shortfall (§11) isn't marked yet: realizations touching the shortfall are flagged `incomplete`, others aren't flagged. Does anything need the broader mark?

## 21. Measurements

Measured by `cargo run --release --example measure` in `crates/core`, on fixed-seed synthetic histories, on one core of one machine (2026-12-29). They set the cost of a recompute from zero. They don't measure `ledger`'s I/O.

| History | Facts | FIFO | LIFO | HIFO | AVG |
|---|---|---|---|---|---|
| DCA: a weekly buy for 10 years, a sale a year | 535 | 16 ms | 13 ms | 14 ms | 19 ms |
| Staker: daily ETH income for 10 years, a sale a month | 3,776 | 64 ms | 81 ms | 53 ms | 105 ms |
| Active trader: 10,000 trades | 10,406 | 0.54 s | 0.63 s | 0.59 s | 0.72 s |
| Active trader: 50,000 trades | 52,006 | 3.2 s | 3.4 s | 3.2 s | 3.7 s |
| Active trader: 100,000 trades | 104,006 | 6.1 s | 6.7 s | 5.9 s | 7.1 s |

- **The fold is linear in facts for every method:** about 50–70 µs a fact for the active trader (two accounts, three assets, swaps valued in USD, linked transfers), with up to 38,000 lots open. The graph (`output: full`) costs about 1.5× that. Appending the last 1% from a checkpoint, with every fact sent, costs about a tenth of a recompute: restoring the open lots and reading every fact dominate.
- **Before the open lots were indexed** (decision 143), sorting them on every spend made HIFO quadratic (5,000 trades: 3.0 s, 572 µs a fact) and FIFO slow with many lots open; an AVG pool's origins likewise.
- **Exact AVG costs grew without bound:** about 5.5 bits a fact. At 4,000 trades the pool's cost had a 21,916-bit denominator and the fold took 21 s; at 10,000 it didn't finish in 5 minutes. Each sale multiplies the cost by (Q−s)/Q, and successive Qs share no factors. Divided costs are now kept to 18 decimals (§5, decision 140): the pool's cost stays at about 82/60 bits all along 100,000 trades.
- **Exact lot costs stay small without rounding:** a lot spent in pieces keeps its first denominator, since c·(q−t)/q telescopes (about 85/71 bits measured).
- **Node volume:** daily income opens a lot a day (3,772 open after 10 years under FIFO) at 17 µs a fact.
- **Not measured:** loading and transferring facts, which is `ledger`'s work, and still the likely bottleneck at these rates; and a real exported history, as opposed to synthetic ones.

## 22. Testing

- **Golden vectors** per method and per edge case (R4), run against every implementation.
- **Properties:**
  - determinism (the same input gives the same output and IDs)
  - conservation (quantity and cost at every spend)
  - the reporting currency's gain is always 0
  - every method gives the same result when all intakes share one unit cost
  - the order of entries within a Spec ID selection doesn't matter
  - resume equals full (§14.5)
  - AVG → lot-based conserves Q and C
- **Differential tests** against any other implementation the engine replaces or is ported to.
- **The graph's rules** (§7.4), on every result.
- **Measurements** (§21): `cargo run --release --example measure` in `crates/core`, on fixed-seed histories.

**In place** (`crates/core/tests/properties.rs`, over random histories with every method): determinism under any input order, the reporting currency's zero gain, quantity conservation per scope, cost conservation (open + realized = what came in), methods agreeing at one unit cost, rounded edges summing to the rounded basis, HIFO blocking only after an unknown cost, Spec ID choosing FIFO's lots giving FIFO's result exactly (IDs included, entries in reverse order), the reporting currency's choice of lots changing no value, periods changing no realization, open node or other diagnostic, method elections converting exactly (each origin's quantity and each scope's cost kept), electing the method in force changing nothing, conservation across elections, opening balances throughout (with and without a basis, dated before the history), declaring a gift's cost and date being exactly opening it with that basis, a price observed for a swap being exactly its own valuation (by any observer, either side, with lower ranks and the unpreferred side at any price, a user's override flagged and nothing else), a basis converted by a price (either way round) being exactly the converted basis stated, a fee recorded on its own (whole or split in two, written at any second) being exactly the exchange's own fee, income at fair value (its own valuation or an observed price) being exactly an opening balance with that basis, an expense being exactly a fee naming no event (only the kind differs), a slash spending exactly what a dangling transfer out would and realizing it at proceeds 0 (a fee on its own, of kind `slash`, in the reporting currency), recognized at that value, cost conservation with fees capitalized and expensed (open + realized + expenses = what came in), a switch converting exactly (nothing changes before it; every open cost, held or on its way, times the rate; the new currency's holdings realized at their worth against their cost and reopened at their quantity; blocked scopes untouched), the new currency gaining exactly nothing after a switch with every entry in the currency in force at its event, electing the currency in force changing nothing (priced or not), filing elections changing no number and listing exactly this book's periods, a rebase rescaling its scope exactly (each origin its largest-remainder share, every cost kept, nothing realized, every other scope untouched) or, where it can't, being exactly a transfer no link explains, an adjustment being exactly a transfer no link explains (a declaration supplying its basis alike), a reorganization dividing exactly (each output floor(quantity × ratio), the cash realized against what it pays, the outputs' cost plus the realized basis equal to the cost before, each part its fraction to 18 decimals per slice when every part issues, everything unknown without fractions), a snapshot changing nothing (every number, node, checkpoint and other diagnostic, with one entry each), infos holding for the whole history (written at any time, after every fact or after `as_of`) and an account's kind and group changing nothing, an alias being exactly one name (facts under the old name computed exactly as under the target, through a chain or not, the book's currency named either way, the old name's own info never read), an alias recorded after a close being held exactly when either asset was used before the period's end (the two kept apart, `held_for_review` at it) and otherwise applying everywhere, a scale correction recorded after a close being held with its retraction exactly when the asset was used before the period's end (the old scale kept, `held_for_review` at both, an account info never held) and otherwise applying to the whole history, the balance being the same in every method with what's held equal to the open lots and the balance equal to them less every shortfall (rebases, adjustments and reorganizations included), a held fact being exactly an absent one (with `held_for_review` at each), closed books never changing up to the period's end whatever is held or dismissed, the book as known at any time being exactly the facts recorded by then sent alone (closes, dismissals and retraction chains recorded on either side), closed books as known at any time after the close being the books as known at the close (but for `held_for_review`, and a late period's own `overlapping_periods`), a reopened period being exactly one never closed, resuming with closes, held and carried facts, withdrawing by retraction chains (undo included) being exactly leaving the withdrawn facts out, a withdrawn period leaving its elections inert and nothing else, and **resume = full** (§14.5) for every method, with and without selections, elections, reporting-currency switches (priced or not), filing elections, rebases, adjustments and reorganizations, balance snapshots, scale corrections (held, dismissed or applied, with the asset under two names), aliases (held, dismissed or applied), retractions, declarations and price observations (written on either side of a cut, valid or not), and as known at any time, over one to three chained cuts at any second (between a transfer's out and its in, and between a selection and its spend), given all facts or only `facts_to_resume`. **Every result these properties compute from zero is checked by `verify` (§7.4), the appended graphs of every resume too,** and resume = full compares the graphs. Every golden vector is also resumed at each of its fact times, through the checkpoint's JSON form, its graph checked by `verify` and its summary checked to be its full output without the graph; the vectors in `graph/` give the graph itself, worked out by hand.
