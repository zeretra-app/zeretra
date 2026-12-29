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
| `facts` | the input facts, valid against the fact schemas, in any order (the engine orders them) |
| `recorded_at` | when present, each fact's `recorded_at` by fact ID: record metadata, beside the facts, never in them. Needed for every fact when a period is closed (spec §13) |
| `known_as_of` | when present, the book as known then (spec §13): only facts recorded by then count, and every fact needs its `recorded_at` |
| `expected` | `realizations`, `income`, `expenses`, `open`, `diagnostics` and, when any, `reconciliation`, `filing` and `aliases`, as below; `graph` when the case checks the graph (spec §7.4) |

`book.method` and `book.reporting_currency` are the method and currency before any `method_election` or
`reporting_currency` among the facts. Every asset's scale is an `asset_info/1` fact among them (spec
§5): there's no other list of assets.

## Output

**Every quantity and amount is an exact decimal string**, never a JSON number. Quantities are
written at their asset's scale (`"9000.00000000"` for a scale of 8), money at its currency's scale:
every entry with money names its `currency`, the reporting currency in force at its event (for `open`, at
the end; spec §10.1). Money is rounded (spec §16); when the exact value differs, it's given beside it as
`<name>_exact`: a decimal if it terminates, otherwise a reduced fraction (`"250000/31"`; a share of a cost always terminates, spec §5). An unknown value
is omitted.

| List | Each entry | Order |
|---|---|---|
| `realizations` | `event`, `scope`, `currency`, `qty`, `proceeds`, `basis`, `gain` (rounded proceeds − rounded basis), `edges`, and `flags` when any apply: `incomplete` (proceeds or basis is unknown), `override_valued` (a user's price override valued the event), in that order | fold order |
| `edges` | what was consumed: a `node`, a `pool` or a `transit`, its `qty` and `cost`. Rounded costs add up exactly to the rounded basis | the method's order |
| `income` | `event`, `scope`, `currency`, `qty`, `kind`, `accrued_at` when given, `value`, and `flags` when any apply: `incomplete` (no value), `override_valued` | fold order |
| `expenses` | `event`, `scope`, `currency`, `qty`, `kind` (`fee`, `funding`, `interest`, `futures_pnl`, `other` or `slash`), `cost`, and `flags: ["incomplete"]` when the cost is unknown | fold order |
| `open` | a `node` or a `pool`, `scope`, `currency`, `qty`, `cost`, and `acquired_at` for nodes | by scope (account, then asset), then oldest first |
| `reconciliation` | per balance snapshot (spec §12): `snapshot`, `scope`, `observed`, `computed` (the balance the facts state: negative when more left than came in), `difference` (observed − computed; absent when `conflicting`), `status` (`matched`, `differs` or `conflicting`); absent means no snapshot | fold order |
| `diagnostics` | `kind`, `severity`, `at` (a fact ID), and `scope` and `qty` when they apply | fold order |
| `filing` | the fiscal periods (IDs) the book is elected to file (spec §10.2); absent means none | by period start |
| `aliases` | the aliases applied (spec §5): `asset`, and `alias_of`, the last target it's read as through any chain. Every other list names only targets; absent means none | by `asset` |

A `node` is `{"origin": "f2"}` for an intake, `{"origin": "f2", "event": "f3"}` for what's left of it
after `f3` or what `f3` carried in, and `{"shortfall": "f4"}` for quantity spent beyond what was open.
A `pool` names the event that produced the AVG pool state: `"pool": "f2"`. A `transit` is what was on its way
to a transfer in when the reporting currency changed to its asset, of one origin:
`{"transit": {"origin": "f1", "into": "t2"}}`.

## The graph

A case with `graph` in `expected` is computed with the full output and its graph compared too (the cases in
`graph/`). Every other case's graph is still checked against the rules it's built by (spec §7.4), and its
summary checked to be its full output without the graph. `graph` holds three lists, in fold order and,
within one event, by scope (account, then asset), then holding (a node before a pool before a transit;
nodes by origin, then event, absent first):

| List | Each entry |
|---|---|
| `nodes` | every node an event created: `event`, `scope`, a `node`, `pool` or `transit` as above, `qty`, `currency`, `cost`, `acquired_at` (not for a pool or a shortfall), and `parent` when it has one: a remainder's node, a pool state's previous state |
| `flows` | where each spent node went: `event`, `scope`, `from` (a `node`, `pool` or `transit`), `qty` (once), `currency`, and `to`: the destinations sharing its cost, each with its `cost`. A destination is a `node`, `pool` or `transit` with its `scope`, or `{"realization": scope}`, `{"proceeds": scope}`, `{"expense": scope}` (the event's, in that scope) or `{"sink": true}` (out of tracking), in that order |
| `restated` | the costs a change of reporting currency converted: `event`, `scope`, the holding, `currency`, `cost` |

A transit group's `scope` is the one it's on its way to. Each cost is rounded on its own, so rounded parts
needn't add up; exact ones do.
