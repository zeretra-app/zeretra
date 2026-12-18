//! The engine's total order of facts (spec §4), and the transfer links it depends on.

use crate::fact::{Body, Fact, FactId, Sequence, Timestamp};
use crate::model::{Diagnostic, DiagnosticKind, Severity};
use std::collections::BTreeMap;

/// The valid links: each transfer side is linked at most once.
#[derive(Debug, Default)]
pub(crate) struct Links {
    /// transfer_out ID → transfer_in ID.
    pub out_to_in: BTreeMap<FactId, FactId>,
    /// transfer_in ID → transfer_out ID.
    pub in_to_out: BTreeMap<FactId, FactId>,
    /// Diagnostics about links, raised when the link fact is folded.
    pub problems: BTreeMap<FactId, Diagnostic>,
}

/// Validates every `TransferLink`. A link must connect an existing `TransferOut` to an existing
/// `TransferIn` of the same asset; a side named by more than one such link makes all of them
/// conflicting, and both sides stay dangling.
pub(crate) fn links(facts: &BTreeMap<&FactId, &Fact>) -> Links {
    let problem = |kind, at: &FactId| Diagnostic {
        kind,
        severity: Severity::Error,
        at: at.clone(),
        scope: None,
        qty: None,
    };
    let mut result = Links::default();
    let mut candidates: Vec<(&FactId, &FactId, &FactId)> = Vec::new();
    for fact in facts.values() {
        let Body::TransferLink { out, into } = &fact.body else {
            continue;
        };
        let out_fact = facts.get(out).map(|f| &f.body);
        let in_fact = facts.get(into).map(|f| &f.body);
        match (out_fact, in_fact) {
            (Some(Body::TransferOut(o)), Some(Body::TransferIn(i))) if o.asset == i.asset => {
                candidates.push((&fact.id, out, into));
            }
            _ => {
                result.problems.insert(
                    fact.id.clone(),
                    problem(DiagnosticKind::InvalidLink, &fact.id),
                );
            }
        }
    }
    let mut uses: BTreeMap<&FactId, usize> = BTreeMap::new();
    for (_, out, into) in &candidates {
        *uses.entry(out).or_default() += 1;
        *uses.entry(into).or_default() += 1;
    }
    for (id, out, into) in candidates {
        if uses[out] > 1 || uses[into] > 1 {
            result
                .problems
                .insert(id.clone(), problem(DiagnosticKind::ConflictingLinks, id));
        } else {
            result.out_to_in.insert(out.clone(), into.clone());
            result.in_to_out.insert(into.clone(), out.clone());
        }
    }
    result
}

type Key<'a> = (&'a Timestamp, Option<&'a Sequence>, &'a FactId);

fn key(fact: &Fact) -> Key<'_> {
    (&fact.occurred_at, fact.source_sequence.as_ref(), &fact.id)
}

/// Orders facts by `occurred_at`, then `source_sequence` (absent first), then fact ID (§4).
/// Causality overrides timestamps: a linked `TransferIn` that would sort before its `TransferOut`
/// goes right after it instead.
/// Returns each fact with its effective time: its own `occurred_at`, or for an anchored
/// `TransferIn`, its `TransferOut`'s. The effective times are in order, so a cut in time splits the
/// fold in two.
pub(crate) fn order<'a>(
    facts: &BTreeMap<&FactId, &'a Fact>,
    links: &Links,
) -> Vec<(&'a Fact, &'a Timestamp)> {
    let mut keyed: Vec<((Key<'a>, bool, &'a FactId), &'a Fact)> = facts
        .values()
        .map(|&fact| {
            let own = key(fact);
            let anchored = links
                .in_to_out
                .get(&fact.id)
                .map(|out| key(facts[out]))
                .filter(|out| *out > own);
            let sort = match anchored {
                Some(out) => (out, true, &fact.id),
                None => (own, false, &fact.id),
            };
            (sort, fact)
        })
        .collect();
    keyed.sort_by(|a, b| a.0.cmp(&b.0));
    keyed
        .into_iter()
        .map(|(((at, _, _), _, _), fact)| (fact, at))
        .collect()
}
