//! Holds the parser to the fact schemas through the contract's shared fixtures (spec §3.2): every
//! valid fixture parses, every invalid one is refused, and so are kinds this engine doesn't read.

use std::path::Path;
use zeretra_cost_basis_contract::{FACTS_DIR, json_files, load_json};
use zeretra_cost_basis_json::{FactError, KINDS, parse_fact};

fn fixtures(kind: &str) -> Vec<std::path::PathBuf> {
    let files = json_files(&Path::new(FACTS_DIR).join("fixtures").join(kind)).expect("fixtures");
    assert!(!files.is_empty(), "no {kind} fixtures");
    files
}

#[test]
fn valid_fixtures_parse() {
    for file in fixtures("valid") {
        let fact = load_json(&file).expect("parses as JSON");
        if let Err(e) = parse_fact(&fact) {
            panic!("{}: {e}", file.display());
        }
    }
}

#[test]
fn invalid_fixtures_are_refused() {
    for file in fixtures("invalid") {
        let fact = load_json(&file).expect("parses as JSON");
        assert!(
            parse_fact(&fact).is_err(),
            "{} was accepted",
            file.display()
        );
    }
}

#[test]
fn newer_kind_versions_are_unsupported() {
    let fact =
        load_json(&Path::new(FACTS_DIR).join("fixtures/invalid/unknown-schema-version.json"))
            .expect("parses as JSON");
    assert!(matches!(parse_fact(&fact), Err(FactError::Unsupported(_))));
}

#[test]
fn the_parser_reads_exactly_the_catalog() {
    let catalog = load_json(&Path::new(FACTS_DIR).join("catalog.json")).expect("catalog");
    let mut listed: Vec<&str> = catalog["kinds"]
        .as_object()
        .expect("kinds")
        .keys()
        .map(String::as_str)
        .collect();
    listed.sort();
    let mut read = KINDS.to_vec();
    read.sort();
    assert_eq!(listed, read);
}
