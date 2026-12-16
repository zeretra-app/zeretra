//! Holds the core to its purity rule: it may depend only on crates in ALLOWED, so a dependency that
//! could bring I/O, an async runtime or a clock can't slip in unnoticed. Extending the list is a
//! deliberate, reviewed decision.

/// Pure arithmetic only: big integers for base units, exact ratios for costs (spec §5).
const ALLOWED: &[&str] = &["num-bigint", "num-rational", "num-integer", "num-traits"];

#[test]
fn core_depends_only_on_allowed_crates() {
    let manifest = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"))
        .expect("core's Cargo.toml is readable");
    let manifest: toml::Table = manifest.parse().expect("core's Cargo.toml parses");
    let mut unexpected = Vec::new();
    for section in ["dependencies", "build-dependencies"] {
        if let Some(deps) = manifest.get(section).and_then(|d| d.as_table()) {
            unexpected.extend(
                deps.keys()
                    .filter(|name| !ALLOWED.contains(&name.as_str()))
                    .map(|name| format!("[{section}] {name}")),
            );
        }
    }
    assert!(
        unexpected.is_empty(),
        "core must stay pure; not allowed: {unexpected:?}"
    );
}
