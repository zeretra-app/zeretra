# Zeretra Redesign: Discussion Doc

> Status: **open**. This doc records the facts about v1, the observed problems, and the questions to settle. Nothing is decided until it appears under [Decisions](#decisions).

## 1. Why redesign? (to be answered first)

The goal is not stated yet. The answer decides almost everything below, so it comes first. Candidate motivations, possibly several:

- **Fewer dependencies** (stdlib-first, supply-chain surface).
- **Engine extraction:** a standalone, testable cost-basis engine (see `../../deluang/lotgraph`) and a separable market-data/oracle service.
- **Simpler structure:** v1's per-service Go modules, workspace, hooks and Helm may be more ceremony than a solo or small team needs.
- **Product shift:** the investor and tax-filer V1 positioning (`v1/docs/gtm/`) may want a different shape than the trading-first milestones assume.
- **Learning / side project.**

**Open:** which of these, ranked? What is explicitly *not* a goal?

## 2. v1 inventory (measured 2026-12-10)

| Area | Size / shape |
|---|---|
| Backend Go (hand-written, excluding generated and test code) | ~14.3k lines across 8 services |
| Backend tests | ~12.2k lines |
| Services (lines) | spot 3.6k · prices 1.6k · auth 1.1k · account 0.9k · binance 0.4k · metals 0.2k · exchangerate 0.2k · health <0.1k |
| Frontend (React + Vite, excluding generated types) | ~12.3k lines |
| OpenAPI contract | ~3.6k lines |
| Migrations | 24 (schema-per-service Postgres) |
| Docs | 101 markdown files |
| History | 141 commits since 2026-02-24 |
| Deploy | Docker, Helm, raw k8s, Makefile plus a machine-local Makefile; Go runs only inside a k3s pod |

**Third-party Go dependencies:** pgx, lib/pq (both, see §3), golang-migrate, golang-jwt, google/uuid, oapi-codegen runtime, x/crypto, gorilla/websocket, go-sqlmock (tests only).

**Cross-service wiring** (`cmd/server/main.go`): everything goes over the in-process bus, with no synchronous calls between services:
- prices ↔ binance (fetch, backfill request/data)
- account → spot (market config activated/frozen, account deleted).

## 3. Observed problems in v1 (verified)

1. **Two Postgres drivers.** `database.go` opens connections with pgx, while sqlc-generated code and the account service use `lib/pq` (`pq.Array`, `*pq.Error`).
2. **Live bug from #1.** `services/account/handler.go:41` `isUniqueViolation` checks for `*pq.Error`, but pgx returns `*pgconn.PgError`. A duplicate account name therefore returns a 500, not a 409.
3. **No repository layer in practice.** CLAUDE.md describes a `repo.go` per service, but there are none. Handlers call sqlc queries directly. That's fine as a choice, but the docs and the code disagree.
4. **Cost-basis orchestration is duplicated three times.** The pure math (`spot/generator.go`) is shared, but load → apply → persist is written separately in inline dispatch, regraph and WA replay. A fix to one can miss the others.
5. **Mocked DB tests.** `mock_querier_test.go` checks the calls made, not the resulting data, and missed #2.
6. **Lot tie-break relies on a random DB UUID.** It is stable only because regraph never recreates lots.
7. **Dev loop friction.** The Go toolchain is only inside the k3s pod, so every build or test goes through `make` and the pod.

## 4. What looks sound (carry forward unless there's a reason)

- Postgres as the store, with exact decimals (`NUMERIC`) and exact rational math in the engine.
- An OpenAPI contract as the boundary between frontend and backend.
- Event-driven links between domains (they made extraction cheap: oracle/market data has no synchronous callers today).
- The cost-basis spec in `v1/docs/algorithms/cost-basis-generators.md`: the invariants, edge cases, and the custom-method and WA-snapshot reasoning.
- The milestone and plan workflow, if the user still wants it. Its weight is up for discussion in §6.

## 5. Strategy options

| Option | What it means | Pros | Cons |
|---|---|---|---|
| **A. Refactor v1 in place** | Fix §3 items as hotfixes and extract the engine within v1 | Lowest risk, keeps history and data | Inherits the structure, if the structure itself is the problem |
| **B. Strangler** | The new repo builds components (lotgraph engine, oracle service) that v1 consumes, and v1 is gradually hollowed out | Incremental, each step is verifiable against v1 | Two codebases for a while |
| **C. Rewrite** | A new system from scratch, porting decisions rather than code | Fresh structure, freedom on stack | Highest risk. Months before parity, and v1 knowledge gets lost in translation |

**Claude's current view, open to challenge:** none of the problems in §3 needs a rewrite. All of them can be fixed in place (A). B is worth it for the two pieces with real independent value: the cost-basis engine and the market-data/oracle service. C only makes sense if a §1 goal (e.g. stdlib-only, or a different product shape) can't be reached incrementally.

## 6. Open questions

1. **Goal** (§1): what is the redesign for, and what's the success test?
2. **Strategy**: A, B or C, or a mix?
3. **Stack**: is Go still the backend? Is "stdlib-first" a hard rule or a preference? (The Postgres driver is the one dependency that's expensive to avoid.)
4. **Shape**: a monolith with in-process modules, a monolith plus extracted engines/services, or separate services?
5. **Repo layout**: a single repo, or several repos under `~/workspace/code/zeretra/` (e.g. `zeretra/`, `lotgraph/`, `oracle/`)? Does `lotgraph` move here?
6. **Workflow**: keep v1's gated milestone workflow and hooks as-is, lighten it, or redesign it?
7. **Dev environment**: should the toolchain be local or pod-only?
8. **v1's future**: frozen, maintained in parallel, or migrated? Is there production data to carry over?
9. **Frontend**: in scope for the redesign, or backend-only?

## Decisions

_None yet._
