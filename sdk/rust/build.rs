// Compiles the bus protocol with protox (a compiler written in Rust), so building needs no protoc or
// buf: only cargo. `backend/` is the include root: a file's import path starts with its service
// (`bus/contract/proto/v1/bus.proto`), and its package is declared inside it (`zeretra.bus.v1`).

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = "../../backend";
    let protos = [format!("{root}/bus/contract/proto/v1/bus.proto")];
    for proto in &protos {
        println!("cargo:rerun-if-changed={proto}");
    }
    let descriptors = protox::compile(&protos, [root])?;
    tonic_prost_build::configure()
        .build_server(true)
        .build_client(true)
        .compile_fds(descriptors)?;
    Ok(())
}
