//! Shared by the tests: the candle schema's validator.

use jsonschema::{Registry, Validator};
use std::path::Path;
use zeretra_oracle_contract::{COMMON_SCHEMA, contract_path, load_json};

pub fn validator() -> Validator {
    let common = load_json(Path::new(COMMON_SCHEMA)).expect("cost-basis's common schema parses");
    let registry = Registry::new()
        .add("urn:zeretra:facts:common", common)
        .and_then(|r| r.prepare())
        .expect("the common schema registers");
    let schema = load_json(&contract_path("prices/candle.schema.json")).expect("schema parses");
    jsonschema::options()
        .with_registry(&registry)
        .offline()
        .build(&schema)
        .expect("the candle schema compiles")
}
