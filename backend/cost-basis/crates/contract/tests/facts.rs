//! The fact schemas (`contract/facts/`, spec §3.1–§3.3): the catalog is consistent, every schema
//! can only describe c1 canonical JSON, valid fixtures pass, invalid ones fail, and every golden
//! vector's facts are valid.

use jsonschema::{Registry, Validator};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use zeretra_cost_basis_contract::{
    FACTS_DIR, RELEASE_FILE, VECTORS_DIR, json_files, load_case, load_json,
};

const COMMON_ID: &str = "urn:zeretra:facts:common";

fn facts_path(relative: &str) -> PathBuf {
    Path::new(FACTS_DIR).join(relative)
}

/// The catalog's kinds: kind version → (schema path, arrival release).
fn catalog() -> BTreeMap<String, (String, String)> {
    let catalog = load_json(&facts_path("catalog.json")).expect("catalog.json parses");
    catalog["kinds"]
        .as_object()
        .expect("catalog.json has kinds")
        .iter()
        .map(|(kind, entry)| {
            let schema = entry["schema"].as_str().expect("a schema path").to_owned();
            let arrives = entry["arrives"].as_str().expect("an arrival").to_owned();
            (kind.clone(), (schema, arrives))
        })
        .collect()
}

/// One validator per kind version, with the common schema registered for references. Offline:
/// a reference outside the contract fails instead of being fetched.
fn validators() -> BTreeMap<String, Validator> {
    let common = load_json(&facts_path("common.schema.json")).expect("common schema parses");
    let registry = Registry::new()
        .add(COMMON_ID, common)
        .and_then(|r| r.prepare())
        .expect("the common schema registers");
    catalog()
        .into_iter()
        .map(|(kind, (schema, _))| {
            let schema = load_json(&facts_path(&schema)).expect("kind schema parses");
            let validator = jsonschema::options()
                .with_registry(&registry)
                .offline()
                .build(&schema)
                .unwrap_or_else(|e| panic!("{kind}: schema doesn't compile: {e}"));
            (kind, validator)
        })
        .collect()
}

/// Why a fact is invalid, or None when it's valid. A fact whose kind version isn't in the catalog
/// is invalid: unknown kinds and newer versions are refused, never skipped (§3.3).
fn problem(validators: &BTreeMap<String, Validator>, fact: &Value) -> Option<String> {
    let Some(kind) = fact.get("schema_version").and_then(Value::as_str) else {
        return Some("no schema_version".into());
    };
    let Some(validator) = validators.get(kind) else {
        return Some(format!("{kind} isn't in the catalog"));
    };
    let errors: Vec<_> = validator.iter_errors(fact).map(|e| e.to_string()).collect();
    (!errors.is_empty()).then(|| errors.join("; "))
}

fn semver(text: &str) -> (u64, u64, u64) {
    let parts: Vec<u64> = text
        .split('.')
        .map(|p| {
            p.parse()
                .unwrap_or_else(|_| panic!("{text} isn't a semver"))
        })
        .collect();
    assert_eq!(parts.len(), 3, "{text} isn't a semver");
    (parts[0], parts[1], parts[2])
}

#[test]
fn the_catalog_lists_every_schema_and_each_schema_is_its_entry() {
    let catalog = catalog();
    for (kind, (schema, _)) in &catalog {
        let schema = load_json(&facts_path(schema)).expect("listed schema exists and parses");
        let (name, version) = kind.split_once('/').expect("a kind version is name/N");
        assert_eq!(
            schema["$id"],
            format!("urn:zeretra:facts:{name}:{version}"),
            "{kind}: $id"
        );
        assert_eq!(schema["title"], kind.as_str(), "{kind}: title");
        assert_eq!(
            schema["properties"]["schema_version"]["const"],
            kind.as_str(),
            "{kind}: const"
        );
    }
    let listed: BTreeSet<_> = catalog.values().map(|(s, _)| facts_path(s)).collect();
    let on_disk: BTreeSet<_> = json_files(Path::new(FACTS_DIR))
        .expect("facts folder is readable")
        .into_iter()
        .filter(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().ends_with(".schema.json"))
        })
        .filter(|p| *p != facts_path("common.schema.json"))
        .collect();
    assert_eq!(
        listed, on_disk,
        "every kind schema is in the catalog, and only those"
    );
}

#[test]
fn every_kind_arrives_no_later_than_the_current_release() {
    let release: toml::Table = std::fs::read_to_string(RELEASE_FILE)
        .expect("release.toml is readable")
        .parse()
        .expect("release.toml parses");
    let release = semver(release["release"].as_str().expect("release is a string"));
    for (kind, (_, arrives)) in catalog() {
        assert!(
            semver(&arrives) <= release,
            "{kind} arrives in {arrives}, after the release"
        );
    }
}

/// c1 holds only strings, objects and arrays, and every object is closed: a schema that allowed
/// a number, a null, a boolean or an unknown field would describe facts c1 can't encode.
#[test]
fn every_schema_describes_only_c1_json() {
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
                for key in ["const", "enum"] {
                    let values: Vec<&Value> = match map.get(key) {
                        Some(Value::Array(vs)) if key == "enum" => vs.iter().collect(),
                        Some(v) if key == "const" => vec![v],
                        _ => vec![],
                    };
                    if values.iter().any(|v| !v.is_string()) {
                        problems.push(format!("{path}: non-string {key}"));
                    }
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
    for file in json_files(Path::new(FACTS_DIR)).expect("facts folder is readable") {
        let name = file.to_string_lossy();
        if name.ends_with(".schema.json") {
            walk(
                &name,
                &load_json(&file).expect("schema parses"),
                &mut problems,
            );
        }
    }
    assert!(
        problems.is_empty(),
        "schemas outside c1:\n{}",
        problems.join("\n")
    );
}

#[test]
fn valid_fixtures_pass() {
    let validators = validators();
    let files = json_files(&facts_path("fixtures/valid")).expect("valid fixtures are readable");
    assert!(!files.is_empty());
    let problems: Vec<_> = files
        .iter()
        .filter_map(|f| {
            let fact = load_json(f).expect("fixture parses");
            problem(&validators, &fact).map(|p| format!("{}: {p}", f.display()))
        })
        .collect();
    assert!(
        problems.is_empty(),
        "valid fixtures rejected:\n{}",
        problems.join("\n")
    );
}

#[test]
fn invalid_fixtures_fail() {
    let validators = validators();
    let files = json_files(&facts_path("fixtures/invalid")).expect("invalid fixtures are readable");
    assert!(!files.is_empty());
    let accepted: Vec<_> = files
        .iter()
        .filter(|f| problem(&validators, &load_json(f).expect("fixture parses")).is_none())
        .map(|f| f.display().to_string())
        .collect();
    assert!(
        accepted.is_empty(),
        "invalid fixtures accepted:\n{}",
        accepted.join("\n")
    );
}

#[test]
fn every_vector_fact_is_valid() {
    let validators = validators();
    let mut problems = Vec::new();
    for file in json_files(Path::new(VECTORS_DIR)).expect("vectors are readable") {
        let case = load_case(&file).expect("vector parses");
        for fact in &case.facts {
            if let Some(p) = problem(&validators, fact) {
                problems.push(format!("{} {}: {p}", file.display(), fact["id"]));
            }
        }
    }
    assert!(
        problems.is_empty(),
        "invalid vector facts:\n{}",
        problems.join("\n")
    );
}
