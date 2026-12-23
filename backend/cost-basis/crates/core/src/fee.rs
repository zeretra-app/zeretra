//! Fees (spec §9.4): every `Fee` naming an exchange or a transfer out, checked once before the
//! fold and indexed by that event. A joined fee is paid as part of its event, at the event's
//! position, exactly like the event's own fee: the same fee recorded inline or on its own gives
//! the same books. Any other fee is an expense at its own time.

use crate::fact::{Body, Decimal, Fact, FactId};
use crate::model::{Diagnostic, DiagnosticKind, Scope, Severity};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Default)]
pub(crate) struct Fees {
    /// event → the fees paid as part of it, in fact ID order.
    pub by_event: BTreeMap<FactId, Vec<(Scope, Decimal)>>,
    /// The fees paid as part of an event: not folded at their own time.
    pub joined: BTreeSet<FactId>,
    /// Diagnostics about `Fee` facts, raised when they're folded.
    pub problems: BTreeMap<FactId, Diagnostic>,
}

/// The kinds a fee can be paid as part of.
fn joinable(fact: &Fact) -> bool {
    matches!(fact.body, Body::Exchange(_) | Body::TransferOut(_))
}

pub(crate) fn fees(facts: &BTreeMap<&FactId, &Fact>) -> Fees {
    let mut result = Fees::default();
    for fact in facts.values() {
        let Body::Fee {
            account,
            asset,
            qty,
            for_event: Some(event),
        } = &fact.body
        else {
            continue;
        };
        match facts.get(event) {
            Some(target) if joinable(target) => {
                let scope = Scope {
                    account: account.clone(),
                    asset: asset.clone(),
                };
                result
                    .by_event
                    .entry(event.clone())
                    .or_default()
                    .push((scope, qty.clone()));
                result.joined.insert(fact.id.clone());
            }
            // A fee for a deposit, an income or another kind: nothing carries it.
            Some(_) => {}
            None => {
                result.problems.insert(
                    fact.id.clone(),
                    Diagnostic {
                        kind: DiagnosticKind::InvalidFee,
                        severity: Severity::Error,
                        at: fact.id.clone(),
                        scope: None,
                        qty: None,
                    },
                );
            }
        }
    }
    result
}
