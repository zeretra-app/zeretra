# Golden vectors

Maintained by **cost-basis**: the engine's behaviour, as executable cases.

Fact sets with the output a correct engine must produce (spec R4). Every engine implementation runs
all of them. They're JSON so they can be reviewed and diffed.

A case's `facts` are real facts, valid against the schemas in [`../facts/`](../facts/). **The rest of
the format is provisional:** `book`, `assets` and `expected` follow the spec's names but may change
shape until the engine's output is settled.

## A case

One JSON file per case, grouped by topic (`fifo/`, `avg/`, `transfers/`, ...):

| Field | Holds |
|---|---|
| `description` | what the case checks, in one sentence |
| `book` | `method`, `reporting_currency`, `regime` |
| `assets` | each asset's `id` and `scale` |
| `facts` | the input facts, valid against the fact schemas, in any order (the engine orders them) |
| `expected` | `realizations`, `open` nodes and `diagnostics` |

**Every quantity and amount is an exact decimal string**, never a JSON number.
