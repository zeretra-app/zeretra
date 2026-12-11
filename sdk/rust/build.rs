// Compiles the contracts' Protobuf files with protox (a compiler written in Rust), so building needs
// no protoc or buf: only cargo.

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let contracts = "../../contracts";
    let protos = [format!("{contracts}/bus/bus.proto")];
    for proto in &protos {
        println!("cargo:rerun-if-changed={proto}");
    }
    let descriptors = protox::compile(&protos, [contracts])?;
    tonic_prost_build::configure()
        .build_server(true)
        .build_client(true)
        .compile_fds(descriptors)?;
    Ok(())
}
