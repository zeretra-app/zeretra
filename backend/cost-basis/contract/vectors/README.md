# Golden vectors

Maintained by **cost-basis**: the engine's behaviour, as executable cases.

Fact sets with the output a correct engine must produce (spec R4). Every engine implementation runs
all of them, and the output must equal `expected` exactly (`crates/contract/tests/golden.rs`). They're
JSON so they can be reviewed and diffed. **Expected values are worked out by hand,** never copied from
an engine's output: each case's description says what it checks.

## A case

One JSON file per case, grouped by topic (`fifo/`, `avg/`, `transfers/`, ...):

| Field | Holds |
|---|---|
| `description` | what the case checks, in one sentence |
| `book` | `method` (`fifo`, `lifo`, `hifo`, `avg`, `spec_id`), `reporting_currency`, `regime` (`neutral`) |
| `assets` | each asset's `id` and `scale` |
| `facts` | the input facts, valid against the fact schemas, in any order (the engine orders them) |
| `recorded_at` | when present, each fact's `recorded_at` by fact ID: record metadata, beside the facts, never in them. Needed for every fact when a period is closed (spec §13) |
| `expected` | `realizations`, `income`, `expenses`, `open` and `diagnostics`, as below |

`book.method` is the method before any `method_election` among the facts; `assets` stands in for
`AssetInfo` facts until that kind exists.

## Output

**Every quantity and amount is an exact decimal string**, never a JSON number. Quantities are
written at their asset's scale (`"9000.00000000"` for a scale of 8), money at the reporting
currency's. Money is rounded (spec §16); when the exact value differs, it's given beside it as
`<name>_exact`: a decimal if it terminates, otherwise a reduced fraction (`"100/3"`). An unknown value
is omitted.

| List | Each entry | Order |
|---|---|---|
| `realizations` | `event`, `scope`, `qty`, `proceeds`, `basis`, `gain` (rounded proceeds − rounded basis), `edges`, and `flags` when any apply: `incomplete` (proceeds or basis is unknown), `override_valued` (a user's price override valued the event), in that order | fold order |
| `edges` | what was consumed: a `node` or a `pool`, its `qty` and `cost`. Rounded costs add up exactly to the rounded basis | the method's order |
| `income` | `event`, `scope`, `qty`, `kind`, `accrued_at` when given, `value`, and `flags` when any apply: `incomplete` (no value), `override_valued` | fold order |
| `expenses` | `event`, `scope`, `qty`, `kind` (`fee`, `funding`, `interest`, `futures_pnl`, `other` or `slash`), `cost`, and `flags: ["incomplete"]` when the cost is unknown | fold order |
| `open` | a `node` or a `pool`, `scope`, `qty`, `cost`, and `acquired_at` for nodes | by scope (account, then asset), then oldest first |
| `diagnostics` | `kind`, `severity`, `at` (a fact ID), and `scope` and `qty` when they apply | fold order |

A `node` is `{"origin": "f2"}` for an intake, `{"origin": "f2", "event": "f3"}` for what's left of it
after `f3` or what `f3` carried in, and `{"shortfall": "f4"}` for quantity spent beyond what was open.
A `pool` names the event that produced the AVG pool state: `"pool": "f2"`.
