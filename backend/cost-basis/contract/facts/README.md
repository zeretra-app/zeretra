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
- Shared fixtures: valid facts every implementation accepts and re-emits byte for byte, and invalid
  ones it rejects.

Empty until the first schema. Until then, the golden vectors in [`../vectors/`](../vectors/) write
facts in a provisional JSON form.
