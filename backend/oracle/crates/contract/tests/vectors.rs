//! The batch vectors (`contract/vectors/`): every case parses, every candle in it is valid
//! against `candle/1` (an invalid case breaks a batch rule, never the schema), a valid case's hash
//! is the hash of its canonical bytes, and its event agrees with the README's formats and parses as
//! `PricesObserved`. That a correct oracle derives exactly these is checked against its core, once
//! there is one.

mod common;

use prost_reflect::{DescriptorPool, DynamicMessage};
use serde_json::Value;
use sha2::{Digest, Sha256};
use zeretra_oracle_contract::{Case, PROBLEMS, PROTO_ROOT, contract_path, json_files, load_case};

fn cases(folder: &str) -> Vec<(String, Case)> {
    let files = json_files(&contract_path(folder)).expect("vectors are readable");
    assert!(!files.is_empty(), "{folder} has cases");
    files
        .iter()
        .map(|f| {
            (
                f.display().to_string(),
                load_case(f).unwrap_or_else(|e| panic!("{e}")),
            )
        })
        .collect()
}

/// The c1 bytes of a document holding only strings, objects and arrays (the schema allows
/// nothing else): keys sorted, no whitespace, serde_json's escaping, which is JCS's for strings.
/// Keys are sorted here, not left to serde_json's map, whose order depends on a feature flag.
fn canonical(value: &Value, out: &mut String) {
    match value {
        Value::String(s) => out.push_str(&serde_json::to_string(s).expect("a string encodes")),
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                canonical(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut keys: Vec<_> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (i, key) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                canonical(&Value::String(key.clone()), out);
                out.push(':');
                canonical(&map[key], out);
            }
            out.push('}');
        }
        other => panic!("not c1: {other}"),
    }
}

fn batch_hash(batch: &[Value]) -> String {
    let mut bytes = String::new();
    for candle in batch {
        canonical(candle, &mut bytes);
        bytes.push('\n');
    }
    let mut hasher = Sha256::new();
    hasher.update(b"zeretra:prices:c1");
    hasher.update(bytes.as_bytes());
    let hex: String = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("sha256:c1:{hex}")
}

fn pool() -> DescriptorPool {
    protox::Compiler::new([PROTO_ROOT])
        .expect("the include root opens")
        .include_imports(true)
        .open_file("oracle/contract/proto/v1/events.proto")
        .expect("events.proto compiles")
        .descriptor_pool()
}

#[test]
fn every_candle_in_every_case_is_valid() {
    let validator = common::validator();
    let mut problems = Vec::new();
    for (file, case) in cases("vectors/batches/valid")
        .into_iter()
        .chain(cases("vectors/batches/invalid"))
    {
        assert!(!case.description.is_empty(), "{file}: no description");
        for candle in &case.batch {
            for error in validator.iter_errors(candle) {
                problems.push(format!("{file}: {error}"));
            }
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn valid_cases_hash_their_bytes_and_describe_their_event() {
    let pool = pool();
    let message = pool
        .get_message_by_name("zeretra.oracle.v1.PricesObserved")
        .expect("PricesObserved exists");
    for (file, case) in cases("vectors/batches/valid") {
        let expected = &case.expected;
        assert!(expected.valid, "{file}: in valid/");
        assert!(
            expected.problem.is_none() && expected.at.is_none(),
            "{file}: a problem"
        );
        assert!(!case.batch.is_empty(), "{file}: empty");
        let hash = expected.batch_hash.as_deref().expect("a batch hash");
        assert_eq!(batch_hash(&case.batch), hash, "{file}: batch_hash");

        let event = expected.event.as_ref().expect("an event");
        let payload = &event.payload;
        assert_eq!(event.scope, "global", "{file}: scope");
        assert_eq!(
            payload["batchHash"], hash,
            "{file}: the payload's batchHash"
        );
        assert!(
            payload.get("batchRef").is_none(),
            "{file}: batchRef is the oracle's own"
        );
        DynamicMessage::deserialize(message.clone(), payload)
            .unwrap_or_else(|e| panic!("{file}: the payload isn't PricesObserved: {e}"));

        let first = &case.batch[0];
        let field = |name: &str| first[name].as_str().expect("a string field").to_owned();
        let series = format!(
            "{}:{}:{}",
            field("source"),
            field("market"),
            field("interval")
        );
        let last = &case.batch[case.batch.len() - 1];
        assert_eq!(event.key, series, "{file}: key");
        assert_eq!(
            event.id,
            format!(
                "oracle:prices:{series}:{}-{}",
                field("position"),
                last["position"].as_str().expect("a position")
            ),
            "{file}: id"
        );
    }
}

#[test]
fn invalid_cases_name_a_known_problem_and_its_candle() {
    for (file, case) in cases("vectors/batches/invalid") {
        let expected = &case.expected;
        assert!(!expected.valid, "{file}: in invalid/");
        assert!(
            expected.batch_hash.is_none() && expected.event.is_none(),
            "{file}: an event"
        );
        let problem = expected.problem.as_deref().expect("a problem");
        assert!(
            PROBLEMS.contains(&problem),
            "{file}: unknown problem {problem}"
        );
        match (problem, expected.at.as_deref()) {
            ("empty_batch", None) => assert!(case.batch.is_empty(), "{file}: not empty"),
            ("empty_batch", Some(_)) => panic!("{file}: empty_batch has no candle"),
            (_, None) => panic!("{file}: no at"),
            (_, Some(at)) => assert!(
                case.batch.iter().any(|c| c["position"] == at),
                "{file}: no candle at position {at}"
            ),
        }
    }
}

#[test]
fn every_problem_has_a_case() {
    let named: Vec<_> = cases("vectors/batches/invalid")
        .into_iter()
        .filter_map(|(_, case)| case.expected.problem)
        .collect();
    for problem in PROBLEMS {
        assert!(named.iter().any(|p| p == problem), "no case for {problem}");
    }
}
