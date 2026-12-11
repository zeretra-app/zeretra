# Zeretra

A portfolio and trading tracker.

**Status:** design phase, with an engine-first scaffold. Nothing is implemented yet.

## Layout

```
release.toml          the release number every component shares
sdk/rust/             shared infrastructure for Rust services (generated contract types)
backend/<service>/    a service: its implementation, and its contract/ (what it promises others)
backend/cost-basis/   the cost-basis engine (Rust workspace); its contract holds the facts and golden vectors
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
