//! Periods (spec §13): checked once, in fold order, before the fold. Each problem is raised at the
//! period it's found at, so it depends only on what sorts before it.

use crate::fact::{Body, Fact, FactId, PeriodKind, Timestamp};
use crate::model::{Diagnostic, DiagnosticKind, Severity};
use std::collections::BTreeMap;

/// Diagnostics about `PeriodDefinition` facts, raised when they're folded.
#[derive(Default)]
pub(crate) struct Periods {
    pub problems: BTreeMap<FactId, Diagnostic>,
}

/// Checks every period, in fold order: a fiscal period overlapping an earlier fiscal one gets
/// `overlapping_periods`. Periods are half-open, so one ending where the next starts doesn't
/// overlap it.
pub(crate) fn periods(ordered: &[(&Fact, &Timestamp)]) -> Periods {
    let mut fiscal: Vec<(&Timestamp, &Timestamp)> = Vec::new();
    let mut problems = BTreeMap::new();
    for (fact, _) in ordered {
        let Body::PeriodDefinition {
            start,
            end,
            kind: PeriodKind::Fiscal,
        } = &fact.body
        else {
            continue;
        };
        if fiscal.iter().any(|(s, e)| start < *e && *s < end) {
            problems.insert(
                fact.id.clone(),
                Diagnostic {
                    kind: DiagnosticKind::OverlappingPeriods,
                    severity: Severity::Error,
                    at: fact.id.clone(),
                    scope: None,
                    qty: None,
                },
            );
        }
        fiscal.push((start, end));
    }
    Periods { problems }
}
