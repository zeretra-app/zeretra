# Canonical encoding

Maintained by **ledger**; ingest and cost-basis review changes. The canonical encoding used for
hashing: version `c1`, a strict profile of RFC 8785 (JCS), hashed with SHA-256. The rules are in
[`docs/cost-basis-model.md`](../../../../docs/cost-basis-model.md) §3.1. It works on any JSON
document and knows nothing about fact kinds.

This folder will hold the conformance vectors: input → canonical bytes → hash, including inputs the
encoder must **reject** (numbers, `null`, non-ASCII keys, malformed timestamps). Every
implementation, in every language, passes them.

Empty until the first implementation.
