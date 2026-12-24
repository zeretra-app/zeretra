//! Closes and review (spec §13): which facts a close holds, and where a dismissed one is folded.
//! Worked out once, before the fold, from IDs, times and `recorded_at` alone.
//!
//! A close of a fiscal period freezes everything before the period's end: a fact recorded after
//! the close is **late** when it would change anything before that end. A late fact is held
//! (computed as if absent) until the period is reopened (the close retracted) or the fact is
//! dismissed. A dismissed event is carried: folded at the end of the closed periods instead of at
//! its time, with its own date kept. A dismissed reference (a link, selection, declaration,
//! observation, election or retraction) has nothing to carry and is left out.

use crate::fact::{Body, Fact, FactId, PeriodKind, Timestamp};
use crate::model::{Diagnostic, DiagnosticKind, Severity};
use std::collections::{BTreeMap, BTreeSet};

/// A fact's standing under the closes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Status {
    OnTime,
    /// Late and not dismissed: computed as if absent, with `held_for_review`.
    Held,
    /// A late event dismissed: folded at this time.
    Carried(Timestamp),
    /// A late reference dismissed: left out.
    LeftOut,
}

#[derive(Default)]
pub(crate) struct Review<'a> {
    pub status: BTreeMap<&'a FactId, Status>,
    /// Diagnostics about closes, raised when they're reached in the fold.
    pub problems: BTreeMap<FactId, Diagnostic>,
}

impl Review<'_> {
    pub fn of(&self, id: &FactId) -> &Status {
        self.status.get(id).unwrap_or(&Status::OnTime)
    }
}

/// A fact that moves quantity: what's dismissed is carried. Every other kind is a reference.
fn event(body: &Body) -> bool {
    matches!(
        body,
        Body::Exchange(_)
            | Body::TransferIn(_)
            | Body::TransferOut(_)
            | Body::OpeningBalance { .. }
            | Body::Income { .. }
            | Body::Fee { .. }
            | Body::Expense { .. }
            | Body::Slash { .. }
            | Body::Rebase { .. }
            | Body::Reorganization { .. }
            | Body::Adjustment { .. }
    )
}

/// A counting close: its period's end, and when it was recorded.
struct Close<'a> {
    end: &'a Timestamp,
    at: &'a Timestamp,
}

struct Reviewer<'a, 'f> {
    facts: &'f BTreeMap<&'a FactId, &'a Fact>,
    recorded: &'a BTreeMap<FactId, Timestamp>,
    closes: Vec<Close<'a>>,
    /// fact → when the earliest counting dismissal of it was recorded.
    dismissed: BTreeMap<&'a FactId, &'a Timestamp>,
    status: BTreeMap<&'a FactId, Status>,
    visiting: BTreeSet<&'a FactId>,
}

impl<'a> Reviewer<'a, '_> {
    /// The earliest time a fact changes the books (`None`: it changes no money). An event changes
    /// them from its time, a joined fee from its event's; a reference from the earliest of its own
    /// time and the folds of what it names (a carried target: where it's carried to); a retraction
    /// from what withdrawing its target changes.
    fn reach(&mut self, id: &'a FactId) -> Option<Timestamp> {
        let fact = self.facts[id];
        let earliest = |t: Option<Timestamp>, e: &mut Option<Timestamp>| {
            if let Some(t) = t
                && e.as_ref().is_none_or(|e| &t < e)
            {
                *e = Some(t);
            }
        };
        let named: Vec<&'a FactId> = match &fact.body {
            // A snapshot observes; it changes no money (§12).
            Body::PeriodDefinition { .. }
            | Body::PeriodClose { .. }
            | Body::Dismiss { .. }
            | Body::BalanceSnapshot { .. } => {
                return None;
            }
            Body::Retract { fact: target, .. } => {
                return match self.facts.get(target) {
                    Some(t) => self.touched(&t.id),
                    None => None,
                };
            }
            // An election takes effect at its period's start (§8.3, §10).
            Body::MethodElection { .. }
            | Body::ReportingCurrency { .. }
            | Body::FilingElection { .. } => return Some(self.effective(id)),
            Body::TransferLink { out, into } => vec![out, into],
            Body::LotSelect { spend, .. } => vec![spend],
            Body::BasisDeclaration { intake, .. } => vec![intake],
            Body::PriceObservation { for_event, .. } => for_event.iter().collect(),
            // A fee changes its event's fold only when it's paid as part of it (§9.4).
            Body::Fee {
                for_event: Some(event),
                ..
            } if self
                .facts
                .get(event)
                .is_some_and(|e| matches!(e.body, Body::Exchange(_) | Body::TransferOut(_))) =>
            {
                vec![event]
            }
            _ => Vec::new(),
        };
        let mut reach = Some(fact.occurred_at.clone());
        for target in named {
            if let Some(t) = self.facts.get(target) {
                let t = self.fold_point(&t.id);
                earliest(t, &mut reach);
            }
        }
        reach
    }

    /// Where a named fact is folded: where it's carried to, or at its own time (an election: its
    /// period's start).
    fn fold_point(&mut self, id: &'a FactId) -> Option<Timestamp> {
        match self.status(id) {
            Status::Carried(at) => Some(at),
            Status::LeftOut => None,
            Status::OnTime | Status::Held => Some(self.effective(id)),
        }
    }

    /// A fact's own time in the fold: an election's is its period's start.
    fn effective(&self, id: &FactId) -> Timestamp {
        let fact = self.facts[id];
        let period = match &fact.body {
            Body::MethodElection { from_period, .. }
            | Body::ReportingCurrency { from_period, .. } => from_period,
            Body::FilingElection { period, .. } => period,
            _ => return fact.occurred_at.clone(),
        };
        match self.facts.get(period).map(|p| &p.body) {
            Some(Body::PeriodDefinition { start, .. }) => start.clone(),
            _ => fact.occurred_at.clone(),
        }
    }

    /// What withdrawing a fact changes, from when. A period: from its start (its elections lapse).
    /// A late fact not carried was never in the books, so withdrawing it changes nothing a close
    /// froze.
    fn touched(&mut self, id: &'a FactId) -> Option<Timestamp> {
        match &self.facts[id].body {
            Body::PeriodDefinition { start, .. } => Some(start.clone()),
            Body::PeriodClose { .. } | Body::Dismiss { .. } => None,
            _ => match self.status(id) {
                Status::OnTime => self.reach(id),
                Status::Carried(at) => Some(at),
                Status::Held | Status::LeftOut => None,
            },
        }
    }

    fn status(&mut self, id: &'a FactId) -> Status {
        if let Some(s) = self.status.get(id) {
            return s.clone();
        }
        if !self.visiting.insert(id) {
            return Status::OnTime; // a retraction cycle: refused input, decided elsewhere
        }
        let status = self.decide(id);
        self.visiting.remove(id);
        self.status.insert(id, status.clone());
        status
    }

    fn decide(&mut self, id: &'a FactId) -> Status {
        let Some(reach) = self.reach(id) else {
            return Status::OnTime;
        };
        let Some(recorded) = self.recorded.get(id) else {
            return Status::OnTime; // only without a counting close: refused otherwise
        };
        let holding: Vec<&Timestamp> = self
            .closes
            .iter()
            .filter(|c| recorded > c.at && &reach < c.end)
            .map(|c| c.end)
            .collect();
        if holding.is_empty() {
            return Status::OnTime;
        }
        let Some(&dismissed) = self.dismissed.get(id) else {
            return Status::Held;
        };
        if !event(&self.facts[id].body) {
            return Status::LeftOut;
        }
        // Into the first period open when it was dismissed: after every close recorded before.
        let after = self
            .closes
            .iter()
            .filter(|c| c.at < dismissed)
            .map(|c| c.end);
        let at = holding.into_iter().chain(after).max().expect("held by one");
        Status::Carried(at.clone())
    }
}

/// Reviews every fact against the counting closes. `counts` is each fact's standing under the
/// retractions; closes, dismissals and periods are never held, so it doesn't depend on this.
pub(crate) fn review<'a>(
    facts: &BTreeMap<&'a FactId, &'a Fact>,
    counts: impl Fn(&FactId) -> bool,
    recorded: &'a BTreeMap<FactId, Timestamp>,
) -> Review<'a> {
    let mut result = Review::default();
    let mut closes = Vec::new();
    let mut dismissed: BTreeMap<&FactId, &Timestamp> = BTreeMap::new();
    for fact in facts.values().filter(|f| counts(&f.id)) {
        match &fact.body {
            Body::PeriodClose { period } => match facts.get(period).map(|p| &p.body) {
                Some(Body::PeriodDefinition {
                    end,
                    kind: PeriodKind::Fiscal,
                    ..
                }) if counts(period) => {
                    if let Some(at) = recorded.get(&fact.id) {
                        closes.push(Close { end, at });
                    }
                }
                _ => {
                    // Its period was withdrawn: it closes nothing.
                    result.problems.insert(
                        fact.id.clone(),
                        Diagnostic {
                            kind: DiagnosticKind::InvalidClose,
                            severity: Severity::Error,
                            at: fact.id.clone(),
                            scope: None,
                            qty: None,
                        },
                    );
                }
            },
            Body::Dismiss { fact: target, .. } => {
                if let (Some(t), Some(at)) = (facts.get(target), recorded.get(&fact.id)) {
                    let earliest = dismissed.entry(&t.id).or_insert(at);
                    if at < *earliest {
                        *earliest = at;
                    }
                }
            }
            _ => {}
        }
    }
    if closes.is_empty() {
        return result;
    }
    let mut reviewer = Reviewer {
        facts,
        recorded,
        closes,
        dismissed,
        status: BTreeMap::new(),
        visiting: BTreeSet::new(),
    };
    for &id in facts.keys() {
        reviewer.status(id);
    }
    result.status = reviewer
        .status
        .into_iter()
        .filter(|(_, s)| *s != Status::OnTime)
        .collect();
    result
}

/// Whether facts may be connected (a link and its sides, a fee and its event) given what's
/// carried. A carried fact connects only to facts folded at or after its carry time: a fact the
/// closed books folded, the link itself included, saw it as absent, and still does.
pub(crate) fn joins(
    facts: &BTreeMap<&FactId, &Fact>,
    carried: &BTreeMap<&FactId, &Timestamp>,
    parts: &[&FactId],
) -> bool {
    let Some(latest) = parts.iter().filter_map(|p| carried.get(*p)).max() else {
        return true;
    };
    parts
        .iter()
        .all(|p| carried.contains_key(*p) || &facts[*p].occurred_at >= *latest)
}
