//! Infrastructure shared by zeretra's Rust services. No domain logic belongs here
//! (`docs/architecture.md` §11).
//!
//! For now it holds the types generated from `backend/bus/contract/proto/v1/bus.proto`. The `Bus` interface and its
//! gRPC adapter come with the bus conformance suite (`docs/architecture.md` §5.1).

/// The bus member protocol, generated from `backend/bus/contract/proto/v1/bus.proto` (draft).
pub mod bus {
    tonic::include_proto!("zeretra.bus.v1");
}
