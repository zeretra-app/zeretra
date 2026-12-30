//! The candle schema (`contract/prices/`): it describes only c1 JSON, valid fixtures pass, and
//! every invalid fixture fails.

mod common;

use common::validator;
use serde_json::Value;
use zeretra_oracle_contract::{contract_path, json_files, load_json};

#[test]
fn the_schema_is_candle_1() {
    let schema = load_json(&contract_path("prices/candle.schema.json")).expect("schema parses");
    assert_eq!(schema["$id"], "urn:zeretra:oracle:candle:1");
    assert_eq!(schema["title"], "candle/1");
    assert_eq!(schema["properties"]["schema_version"]["const"], "candle/1");
}

/// c1 holds only strings, objects and arrays, and every object is closed.
#[test]
fn the_schema_describes_only_c1_json() {
    fn walk(path: &str, node: &Value, problems: &mut Vec<String>) {
        match node {
            Value::Object(map) => {
                if let Some(t) = map.get("type") {
                    let types: Vec<_> = match t {
                        Value::Array(ts) => ts.iter().filter_map(Value::as_str).collect(),
                        other => other.as_str().into_iter().collect(),
                    };
                    for t in &types {
                        if !["string", "object", "array"].contains(t) {
                            problems.push(format!("{path}: type {t}"));
                        }
                    }
                    if types.contains(&"object")
                        && map.get("additionalProperties") != Some(&Value::Bool(false))
                    {
                        problems.push(format!(
                            "{path}: object without additionalProperties: false"
                        ));
                    }
                }
                let values: Vec<&Value> = match (map.get("const"), map.get("enum")) {
                    (Some(c), _) => vec![c],
                    (_, Some(Value::Array(vs))) => vs.iter().collect(),
                    _ => vec![],
                };
                if values.iter().any(|v| !v.is_string()) {
                    problems.push(format!("{path}: non-string const or enum"));
                }
                for (k, v) in map {
                    walk(&format!("{path}/{k}"), v, problems);
                }
            }
            Value::Array(items) => {
                for (i, v) in items.iter().enumerate() {
                    walk(&format!("{path}/{i}"), v, problems);
                }
            }
            _ => {}
        }
    }
    let mut problems = Vec::new();
    let schema = load_json(&contract_path("prices/candle.schema.json")).expect("schema parses");
    walk("candle.schema.json", &schema, &mut problems);
    assert!(problems.is_empty(), "outside c1:\n{}", problems.join("\n"));
}

#[test]
fn valid_fixtures_pass() {
    let validator = validator();
    let files = json_files(&contract_path("prices/fixtures/valid")).expect("readable");
    assert!(!files.is_empty());
    let problems: Vec<_> = files
        .iter()
        .filter_map(|file| {
            let candle = load_json(file).expect("fixture parses");
            let errors: Vec<_> = validator
                .iter_errors(&candle)
                .map(|e| e.to_string())
                .collect();
            (!errors.is_empty()).then(|| format!("{}: {}", file.display(), errors.join("; ")))
        })
        .collect();
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn invalid_fixtures_fail() {
    let validator = validator();
    let files = json_files(&contract_path("prices/fixtures/invalid")).expect("readable");
    assert!(!files.is_empty());
    let passing: Vec<_> = files
        .iter()
        .filter(|file| validator.is_valid(&load_json(file).expect("fixture parses")))
        .map(|file| file.display().to_string())
        .collect();
    assert!(
        passing.is_empty(),
        "invalid fixtures that pass:\n{}",
        passing.join("\n")
    );
}
