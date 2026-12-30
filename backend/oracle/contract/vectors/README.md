# Batch vectors

A **batch** is what one `prices.observed.v1` event announces: candles of one series, as stored in its
log. Each case here gives a batch and what a correct oracle makes of it. Every oracle implementation
runs them; the pricer runs the valid ones to check what it reads. **Expected values are worked out by
hand**; only the hashes are computed, with a tool independent of any oracle (SHA-256 over the
canonical bytes below).

## A case

One JSON file per case, in `batches/valid/` or `batches/invalid/`:

| Field | Holds |
|---|---|
| `description` | what the case checks, in one sentence |
| `batch` | the candles, in log order, each valid against `candle/1` (every invalid case breaks a rule below, never the schema) |
| `expected` | `valid: true`, the `batch_hash` and the `event`; or `valid: false`, the `problem` and, when a candle causes it, `at`: that candle's `position` |

A valid case's `event` holds the envelope's `id`, `key` and `scope`, and the `payload`: `PricesObserved`
in Protobuf's JSON mapping, without `batchRef` (where a batch is stored is the oracle's own business).

## The batch's bytes and hash

- **Bytes:** each candle's `c1` canonical encoding (`cost-basis-model.md` §3.1), followed by `\n`, in log
  order. Stored compressed or not, the hash is over these bytes.
- **Hash:** `SHA-256("zeretra:prices:c1" ‖ bytes)`, written `sha256:c1:<hex>`, with lower-case hex. The
  prefix keeps a batch's hash apart from a fact's.

## The event

- **ID:** `oracle:prices:{source}:{market}:{interval}:{first_position}-{last_position}`.
- **Key:** `{source}:{market}:{interval}` (key kind `price_series`). **Scope:** `global`.
- **Payload:** the series (`source`, `market`, `interval`, `asset`, `quote`), the first and last
  positions, the earliest and latest `open_time` in the batch, and the `batch_hash`. Intervals map
  `1m` → `INTERVAL_MINUTE`, `1h` → `INTERVAL_HOUR`, `1d` → `INTERVAL_DAY`.

## The rules a batch satisfies

The schema checks each candle's shape. These are the rules it can't express. Candles are checked in
order; the first that breaks a rule is reported, with the first rule it breaks in this list:

| Problem | The candle at `at` |
|---|---|
| `empty_batch` | (no `at`) the batch has no candles |
| `id_mismatch` | its `id` isn't `oracle:{source}:{market}:{interval}:{open_time}:r{revision}` |
| `asset_is_quote` | its `asset` and `quote` are the same |
| `misaligned_open_time` | its `open_time` isn't at the start of a UTC minute (`1m`), hour (`1h`) or day (`1d`) |
| `low_above_open_or_close` | its `low` is above its `open` or its `close` |
| `high_below_open_or_close` | its `high` is below its `open` or its `close` |
| `not_closed` | it was fetched before it closed: `fetched_at` < `open_time` + interval. Fetched exactly at the close counts as closed |
| `mixed_series` | its `source`, `market`, `interval`, `asset` or `quote` differ from the first candle's |
| `positions_not_consecutive` | its `position` isn't one more than the previous candle's |
| `repeated_candle` | an earlier candle in the batch has its `open_time` and `revision` |

Prices are compared as exact decimals (`84238.00` < `84238.15`), never as text or floating point.

**Allowed, and covered by valid cases:** gaps between `open_time`s, a revision of a candle from an
earlier batch, a candle and its revision in one batch, `open_time`s out of order (a revision follows
newer candles), a flat candle, and no `volume`.

**Not checkable within a batch,** and the oracle's to keep: that revision `n` follows revision `n − 1`
of the same candle in the log, and that positions continue from the previous batch.
