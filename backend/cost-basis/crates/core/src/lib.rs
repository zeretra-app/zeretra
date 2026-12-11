//! The cost-basis engine's pure core (`docs/cost-basis-model.md`).
//!
//! A deterministic function from facts and a book to a graph of lots, realizations and diagnostics.
//! It does no I/O and reads no clock: the same facts, book and engine version always give the same
//! output, IDs included. Nothing is implemented yet.

/// This engine's version, recorded in every result's provenance.
pub const ENGINE_VERSION: &str = env!("CARGO_PKG_VERSION");
