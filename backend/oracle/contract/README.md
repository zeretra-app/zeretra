# oracle's contract

What the oracle promises everyone else (`docs/architecture.md` §7.1): the event it publishes, the
candles that event's batch holds, and the rules a published batch satisfies. Maintained by
**oracle**; **ingest** (the pricer, its only consumer so far) reviews changes. No code: `crates/contract`
checks it.

| Folder | Holds |
|---|---|
| `proto/v1/events.proto` | `prices.observed.v1` (`PricesObserved`), a **global** event: its envelope has no tenant. Its catalog entry is the `zeretra.bus.v1.event` option (`bus/contract/proto/v1/catalog.proto`) |
| `prices/candle.schema.json` | `candle/1`, one line of a batch, in JSON Schema (2020-12), describing only `c1` JSON |
| `prices/fixtures/` | candles every implementation accepts (`valid/`) and rejects (`invalid/`, each changing one thing, named by its file name) |
| `vectors/` | batches with what a correct oracle derives from them: its hash and its event, or the problem that refuses it. See `vectors/README.md` |

**Rules:**
- **A published version never changes.** A change to a candle's shape is `candle/2`; a breaking change
  to the event is `prices.observed.v2`, published alongside v1 as long as consumers need it.
- **Every number is an exact decimal string,** as in facts (`cost-basis-model.md` D4). The schema
  borrows cost-basis's building blocks for assets, timestamps and quantities
  (`cost-basis/contract/facts/common.schema.json`), so a candle's price is written exactly as a
  `PriceObservation`'s.
- **What isn't here:** how the oracle fetches, stores or schedules, the mock source's generator, and
  the pricer's rule (ingest's). Those are implementations.
