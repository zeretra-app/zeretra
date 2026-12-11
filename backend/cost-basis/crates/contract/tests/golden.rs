//! The golden vectors: today it checks that every case is well formed; comparing the engine's output
//! with `expected` waits for the engine. That every vector's facts are valid is checked in facts.rs.

use std::path::Path;
use zeretra_cost_basis_contract::{VECTORS_DIR, json_files, load_case};

#[test]
fn every_vector_is_well_formed() {
    let files = json_files(Path::new(VECTORS_DIR)).expect("contract/vectors is readable");
    assert!(!files.is_empty(), "no vectors found in {VECTORS_DIR}");
    let mut problems = Vec::new();
    for file in &files {
        match load_case(file) {
            Ok(case) => {
                let asset_ids: Vec<_> = case.assets.iter().map(|a| a.id.as_str()).collect();
                if !asset_ids.contains(&case.book.reporting_currency.as_str()) {
                    problems.push(format!(
                        "{}: reporting currency has no asset entry",
                        file.display()
                    ));
                }
                if case.facts.is_empty() {
                    problems.push(format!("{}: no facts", file.display()));
                }
            }
            Err(e) => problems.push(e),
        }
    }
    assert!(
        problems.is_empty(),
        "malformed vectors:\n{}",
        problems.join("\n")
    );
}

#[test]
#[ignore = "the engine isn't implemented yet"]
fn engine_matches_every_vector() {
    unimplemented!("run each case through zeretra_cost_basis_core and compare with expected");
}
