//! Basis declarations (spec §9): every `BasisDeclaration`, checked once before the fold and indexed
//! by the intake it's for. Read before the fold, like links and selections, so a declaration holds
//! from the intake on: everything the intake later feeds (transfers, wraps, pools, sales) carries
//! the declared cost.

use crate::fact::{Amount, Body, Fact, FactId, Timestamp};
use crate::model::{Diagnostic, DiagnosticKind, Severity};
use crate::number::to_units;
use crate::order::Links;
use std::collections::BTreeMap;

/// What a valid declaration supplies.
#[derive(Debug)]
pub(crate) struct Declared {
    pub cost: Amount,
    pub acquired_at: Option<Timestamp>,
}

#[derive(Debug, Default)]
pub(crate) struct Declarations {
    /// intake → its declaration. Absent when none is valid, or several conflict.
    pub by_intake: BTreeMap<FactId, Declared>,
    /// Diagnostics about `BasisDeclaration` facts, raised when they're folded.
    pub problems: BTreeMap<FactId, Diagnostic>,
}

/// Whether a declaration may name `intake`: it must have quantity of unknown basis (a `TransferIn`
/// that no link explains in full, an `OpeningBalance` without a basis, or a positive
/// `Adjustment`), and a declared date
/// must not replace the intake's own or come after it.
fn declarable(
    intake: &Fact,
    acquired_at: Option<&Timestamp>,
    facts: &BTreeMap<&FactId, &Fact>,
    links: &Links,
    scales: &BTreeMap<crate::fact::AssetId, u32>,
) -> bool {
    if acquired_at.is_some_and(|a| a > &intake.occurred_at) {
        return false;
    }
    match &intake.body {
        Body::TransferIn(arriving) => match links.in_to_out.get(&intake.id) {
            None => true,
            Some(out) => {
                let Body::TransferOut(leaving) = &facts[out].body else {
                    unreachable!("links are validated");
                };
                let scale = scales[&arriving.asset];
                to_units(&arriving.qty, scale) > to_units(&leaving.qty, scale)
            }
        },
        Body::OpeningBalance {
            basis: None,
            acquired_at: own,
            ..
        } => own.is_none() || acquired_at.is_none(),
        Body::Adjustment { delta, .. } => delta.increase,
        _ => false,
    }
}

pub(crate) fn declarations(
    facts: &BTreeMap<&FactId, &Fact>,
    links: &Links,
    scales: &BTreeMap<crate::fact::AssetId, u32>,
) -> Declarations {
    let problem = |kind, at: &FactId| Diagnostic {
        kind,
        severity: Severity::Error,
        at: at.clone(),
        scope: None,
        qty: None,
    };
    let mut result = Declarations::default();
    let mut by_intake: BTreeMap<&FactId, Vec<&Fact>> = BTreeMap::new();
    for fact in facts.values() {
        let Body::BasisDeclaration {
            intake,
            acquired_at,
            ..
        } = &fact.body
        else {
            continue;
        };
        match facts.get(intake) {
            Some(target) if declarable(target, acquired_at.as_ref(), facts, links, scales) => {
                by_intake.entry(intake).or_default().push(fact);
            }
            _ => {
                result.problems.insert(
                    fact.id.clone(),
                    problem(DiagnosticKind::InvalidDeclaration, &fact.id),
                );
            }
        }
    }
    for (intake, declared) in by_intake {
        if let [only] = declared[..] {
            let Body::BasisDeclaration {
                cost, acquired_at, ..
            } = &only.body
            else {
                unreachable!("grouped declarations");
            };
            result.by_intake.insert(
                intake.clone(),
                Declared {
                    cost: cost.clone(),
                    acquired_at: acquired_at.clone(),
                },
            );
        } else {
            // Two costs for one intake: neither is anybody's single answer.
            for d in declared {
                result.problems.insert(
                    d.id.clone(),
                    problem(DiagnosticKind::ConflictingDeclarations, &d.id),
                );
            }
        }
    }
    result
}
