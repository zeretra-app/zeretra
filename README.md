# Zeretra

A portfolio and trading tracker.

**Status:** design phase, with an engine-first scaffold. Nothing is implemented yet.

## Layout

```
contracts/            language-neutral contracts: bus protocol, events, facts, golden vectors
sdk/rust/             shared infrastructure for Rust services (generated contract types)
backend/cost-basis/   the cost-basis engine (Rust workspace)
docs/                 the spec and the architecture
```

## Development

Needs Rust (the version in `rust-toolchain.toml` is installed automatically by rustup).

```sh
cd backend/cost-basis && cargo test
```

## Documentation

- [Cost-basis engine spec](docs/cost-basis-model.md): the model, the decisions with their reasons, and the open questions
- [Architecture](docs/architecture.md): the services, the bus, the repository layout
