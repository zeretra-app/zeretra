//! The golden vectors (spec R4): every case is well formed, and the engine's output equals its
//! `expected` exactly. That every vector's facts are valid is checked in facts.rs.

use serde_json::json;
use std::collections::BTreeMap;
use std::path::Path;
use zeretra_cost_basis_contract::{VECTORS_DIR, json_files, load_case};
use zeretra_cost_basis_core::{
    AssetId, Book, ComputeRequest, ComputeResult, Fact, FactId, Graph, Output, Timestamp, compute,
    facts_to_resume, verify,
};
use zeretra_cost_basis_json::{
    checkpoint_from_json, checkpoint_to_json, method, parse_fact, render,
};

#[test]
fn every_vector_is_well_formed() {
    let files = json_files(Path::new(VECTORS_DIR)).expect("contract/vectors is readable");
    assert!(!files.is_empty(), "no vectors found in {VECTORS_DIR}");
    let mut problems = Vec::new();
    for file in &files {
        match load_case(file) {
            Ok(case) => {
                let currency = case.book.reporting_currency.as_str();
                let described = case.facts.iter().any(|f| {
                    matches!(
                        f["schema_version"].as_str(),
                        Some("asset_info/1" | "asset_alias/1")
                    ) && f["asset"] == currency
                });
                if !described {
                    problems.push(format!(
                        "{}: reporting currency has no asset_info",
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

/// Every vector, run through the engine: the rendered result must equal `expected` exactly.
#[test]
fn engine_matches_every_vector() {
    let files = json_files(Path::new(VECTORS_DIR)).expect("contract/vectors is readable");
    let mut failures = Vec::new();
    for file in &files {
        let case = load_case(file).expect("vectors are well formed");
        if let Err(why) = run(&case) {
            failures.push(format!("{}: {why}", file.display()));
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n\n"));
}

/// A case's `recorded_at`, as the engine takes it.
fn recorded_at(
    case: &zeretra_cost_basis_contract::Case,
) -> Result<BTreeMap<FactId, Timestamp>, String> {
    case.recorded_at
        .iter()
        .map(|(id, at)| Ok((FactId::new(id.clone())?, Timestamp::parse(at)?)))
        .collect()
}

/// A case's `known_as_of`, as the engine takes it.
fn known_as_of(case: &zeretra_cost_basis_contract::Case) -> Result<Option<Timestamp>, String> {
    case.known_as_of
        .as_deref()
        .map(Timestamp::parse)
        .transpose()
}

fn run(case: &zeretra_cost_basis_contract::Case) -> Result<(), String> {
    let facts = case
        .facts
        .iter()
        .map(parse_fact)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    let request = ComputeRequest {
        book: Book {
            method: method(&case.book.method).ok_or("unknown method")?,
            reporting_currency: AssetId::new(case.book.reporting_currency.clone())
                .expect("an asset ID"),
            regime: case.book.regime.clone(),
        },
        facts,
        as_of: None,
        checkpoint: None,
        recorded_at: recorded_at(case)?,
        known_as_of: known_as_of(case)?,
        output: Output::Full,
    };
    let result = compute(&request).map_err(|e| format!("input refused: {e:?}"))?;
    checked(&result)?;
    // As known then is exactly the facts recorded by then, sent alone (§13).
    if let Some(known) = &request.known_as_of {
        let sent = ComputeRequest {
            facts: request
                .facts
                .iter()
                .filter(|f| &request.recorded_at[&f.id] <= known)
                .cloned()
                .collect(),
            known_as_of: None,
            ..request.clone()
        };
        let mut alone = compute(&sent).map_err(|e| format!("input refused: {e:?}"))?;
        alone.checkpoint.known_as_of = Some(known.clone());
        if alone != result {
            return Err("known_as_of isn't the facts recorded by then, sent alone".into());
        }
    }
    // The summary is the full output without its graph.
    let summary = compute(&ComputeRequest {
        output: Output::Summary,
        ..request.clone()
    })
    .map_err(|e| format!("input refused: {e:?}"))?;
    let without = ComputeResult {
        graph: None,
        ..result.clone()
    };
    if summary.graph.is_some() || summary != without {
        return Err("the summary isn't the full output without its graph".into());
    }
    let mut actual = render(&result);
    if case.expected.graph.is_none() {
        actual.as_object_mut().expect("an object").remove("graph");
    }
    let mut expected = json!({
        "realizations": case.expected.realizations,
        "income": case.expected.income,
        "expenses": case.expected.expenses,
        "open": case.expected.open,
        "reconciliation": case.expected.reconciliation,
        "diagnostics": case.expected.diagnostics,
        "filing": case.expected.filing,
        "aliases": case.expected.aliases,
    });
    if let Some(graph) = &case.expected.graph {
        expected["graph"] = graph.clone();
    }
    if actual == expected {
        return Ok(());
    }
    let mut diff = String::new();
    for key in [
        "realizations",
        "income",
        "expenses",
        "open",
        "reconciliation",
        "diagnostics",
        "filing",
        "aliases",
        "graph",
    ] {
        if actual[key] != expected[key] {
            diff += &format!(
                "{key}:\n  expected {}\n  actual   {}\n",
                serde_json::to_string_pretty(&expected[key]).unwrap(),
                serde_json::to_string_pretty(&actual[key]).unwrap()
            );
        }
    }
    Err(diff)
}

/// The graph of a computation from zero keeps the rules it's built by (spec §7.2).
fn checked(result: &ComputeResult) -> Result<(), String> {
    verify(result)
        .map_err(|problems| format!("the graph breaks its rules:\n  {}", problems.join("\n  ")))
}

/// Every vector, cut at each of its facts' times (§14.5): the prefix up to the cut, then a resume
/// from its checkpoint (written to JSON and read back) with only the facts a resume needs, give
/// exactly the full result.
#[test]
fn every_vector_resumes_at_every_cut() {
    let files = json_files(Path::new(VECTORS_DIR)).expect("contract/vectors is readable");
    let mut failures = Vec::new();
    for file in &files {
        let case = load_case(file).expect("vectors are well formed");
        let facts: Vec<Fact> = case
            .facts
            .iter()
            .map(|f| parse_fact(f).expect("vector facts parse"))
            .collect();
        let book = Book {
            method: method(&case.book.method).expect("a method"),
            reporting_currency: AssetId::new(case.book.reporting_currency.clone())
                .expect("an asset ID"),
            regime: case.book.regime.clone(),
        };
        let recorded_at = recorded_at(&case).expect("recorded_at parses");
        let known_as_of = known_as_of(&case).expect("known_as_of parses");
        let request = |facts: Vec<Fact>| ComputeRequest {
            book: book.clone(),
            facts,
            as_of: None,
            checkpoint: None,
            recorded_at: recorded_at.clone(),
            known_as_of: known_as_of.clone(),
            output: Output::Full,
        };
        let full = compute(&request(facts.clone())).expect("computes");
        let mut cuts: Vec<_> = facts.iter().map(|f| f.occurred_at.clone()).collect();
        cuts.sort();
        cuts.dedup();
        for cut in cuts {
            let mut prefix = request(facts.clone());
            prefix.as_of = Some(cut.clone());
            let prefix = compute(&prefix).expect("computes");
            let stored = checkpoint_to_json(&prefix.checkpoint);
            let checkpoint = checkpoint_from_json(&stored).expect("reads back");
            if checkpoint != prefix.checkpoint {
                failures.push(format!(
                    "{}: checkpoint at {} doesn't round-trip",
                    file.display(),
                    cut.as_str()
                ));
                continue;
            }
            let given = match &checkpoint.cut {
                Some(c) => facts_to_resume(&facts, c).into_iter().cloned().collect(),
                None => facts.clone(),
            };
            let mut rest = request(given);
            rest.checkpoint = Some(checkpoint);
            let rest = compute(&rest).expect("resumes");
            let mut realizations = prefix.realizations.clone();
            realizations.extend(rest.realizations.iter().cloned());
            let mut diagnostics = prefix.diagnostics.clone();
            diagnostics.extend(rest.diagnostics.iter().cloned());
            let mut income = prefix.income.clone();
            income.extend(rest.income.iter().cloned());
            let mut expenses = prefix.expenses.clone();
            expenses.extend(rest.expenses.iter().cloned());
            let mut reconciliation = prefix.reconciliation.clone();
            reconciliation.extend(rest.reconciliation.iter().cloned());
            let mut graph: Graph = prefix.graph.clone().expect("a full output");
            let after = rest.graph.clone().expect("a full output");
            graph.nodes.extend(after.nodes);
            graph.flows.extend(after.flows);
            graph.restated.extend(after.restated);
            if realizations != full.realizations
                || reconciliation != full.reconciliation
                || income != full.income
                || expenses != full.expenses
                || diagnostics != full.diagnostics
                || rest.open != full.open
                || rest.filing != full.filing
                || rest.checkpoint != full.checkpoint
                || Some(graph) != full.graph
            {
                failures.push(format!(
                    "{}: resuming at {} differs",
                    file.display(),
                    cut.as_str()
                ));
            }
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}
