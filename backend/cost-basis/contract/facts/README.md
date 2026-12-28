# Facts

Maintained by **cost-basis**; ingest and ledger (the writers) review changes. The fact schemas from
[`docs/cost-basis-model.md`](../../../../docs/cost-basis-model.md) §3, in **JSON Schema (2020-12)**:
the common fields, plus one schema per fact kind and version (`exchange/1`, `transfer_in/2`). Rules
(spec §3.1–§3.3):

- A schema describes exactly the shape that's hashed and stored: the `c1` canonical JSON (see
  [`ledger/contract/encoding/`](../../../ledger/contract/encoding/)). Facts are stored as their
  canonical bytes and never re-encoded.
- The catalog records the **release each kind version arrives in** (see the root `release.toml`).
  Readers (the engine) support it from that release; writers emit it only from the next one.
- A published kind version never changes; any change, including a new enum value, is the next
  version.

## Layout

| File | Holds |
|---|---|
| `catalog.json` | every kind version, its schema, and the release it arrives in |
| `common.schema.json` | shared building blocks: IDs, quantities, timestamps, amounts |
| `<kind>/<N>.schema.json` | one kind version, e.g. `exchange/1.schema.json` |
| `fixtures/valid/`, `fixtures/invalid/` | facts every implementation must accept, and must reject (each invalid file changes one thing, named by its file name) |

Schemas use URN IDs (`urn:zeretra:facts:exchange:1`), so references never depend on a domain or a
network. `crates/contract` checks all of it, and that every golden vector's facts are valid.

**Not covered yet:** that implementations re-emit valid facts byte for byte. That needs a `c1`
encoder, whose conformance vectors are ledger's (`ledger/contract/encoding/`).

## Kinds so far

`exchange/1`, `transfer_in/1`, `transfer_out/1`, `transfer_link/1` (release `0.0.0`), and
`lot_select/1`, `period_definition/1`, `method_election/1`, `retract/1`, `opening_balance/1`,
`basis_declaration/1`, `price_observation/1`, `income/1`, `fee/1`, `expense/1`, `slash/1`,
`period_close/1`, `dismiss/1`, `reporting_currency/1`, `filing_election/1`, `rebase/1`,
`reorganization/1`, `adjustment/1`, `balance_snapshot/1`, `asset_info/1`, `account_info/1` and `asset_alias/1` (release `0.1.0`:
the engine reads them from `0.1.0`, writers emit them from `0.2.0`). The rest of the spec's facts follow as vectors
need them.
