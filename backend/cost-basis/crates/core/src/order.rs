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
pub(crate) fn links(
    facts: &BTreeMap<&FactId, &Fact>,
    carried: &BTreeMap<&FactId, &Timestamp>,
) -> Links {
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
            (Some(Body::TransferOut(o)), Some(Body::TransferIn(i)))
                if o.asset == i.asset
                    && crate::close::joins(facts, carried, &[&fact.id, out, into]) =>
            {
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

type Key<'a> = (&'a Timestamp, u8, Option<&'a Sequence>, &'a FactId);

/// A fact's place: its time, then elections before everything else at that time and carried facts
/// next, then `source_sequence`, then ID. An election's time is its period's start, so every fact
/// at or after the start uses the new method. A carried fact's time is where it's carried to
/// (§13).
fn key<'a>(
    fact: &'a Fact,
    facts: &BTreeMap<&FactId, &'a Fact>,
    carried: &BTreeMap<&FactId, &'a Timestamp>,
) -> Key<'a> {
    if let Some(at) = carried.get(&fact.id) {
        return (at, 1, fact.source_sequence.as_ref(), &fact.id);
    }
    match &fact.body {
        // An election naming a withdrawn period has no effect: it sits at its own time.
        Body::MethodElection { from_period, .. }
        | Body::ReportingCurrency { from_period, .. }
        | Body::FilingElection {
            period: from_period,
            ..
        } if facts.contains_key(from_period) => {
            let Body::PeriodDefinition { start, .. } = &facts[from_period].body else {
                unreachable!("elections name periods: validated");
            };
            (start, 0, fact.source_sequence.as_ref(), &fact.id)
        }
        // A snapshot observes the balance after everything at its time (§4).
        Body::BalanceSnapshot { .. } => (
            &fact.occurred_at,
            3,
            fact.source_sequence.as_ref(),
            &fact.id,
        ),
        _ => (
            &fact.occurred_at,
            2,
            fact.source_sequence.as_ref(),
            &fact.id,
        ),
    }
}

/// Orders facts by `occurred_at` (an election: its period's start, and before every other fact at
/// that time), then `source_sequence` (absent first), then fact ID (§4).
/// Causality overrides timestamps: a linked `TransferIn` that would sort before its `TransferOut`
/// goes right after it instead.
/// Returns each fact with its effective time: its own `occurred_at`, or for an anchored
/// `TransferIn`, its `TransferOut`'s. The effective times are in order, so a cut in time splits the
/// fold in two.
pub(crate) fn order<'a>(
    facts: &BTreeMap<&FactId, &'a Fact>,
    links: &Links,
    carried: &BTreeMap<&FactId, &'a Timestamp>,
) -> Vec<(&'a Fact, &'a Timestamp)> {
    let mut keyed: Vec<((Key<'a>, bool, &'a FactId), &'a Fact)> = facts
        .values()
        .map(|&fact| {
            let own = key(fact, facts, carried);
            let anchored = links
                .in_to_out
                .get(&fact.id)
                .map(|out| key(facts[out], facts, carried))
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
        .map(|(((at, ..), _, _), fact)| (fact, at))
        .collect()
}
