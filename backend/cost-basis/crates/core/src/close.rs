//! Closes and review (spec §13): which facts a close holds, and where a dismissed one is folded.
//! Worked out once, before the fold, from IDs, times and `recorded_at` alone.
//!
//! A close of a fiscal period freezes everything before the period's end: a fact recorded after
//! the close is **late** when it would change anything before that end. A late fact is held
//! (computed as if absent) until the period is reopened (the close retracted) or the fact is
//! dismissed. A dismissed event is carried: folded at the end of the closed periods instead of at
//! its time, with its own date kept. A dismissed reference (a link, selection, declaration,
//! observation, election or retraction) has nothing to carry and is left out.

use crate::fact::{AssetId, Body, Fact, FactId, PeriodKind, Timestamp};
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
    /// Every use of an asset by a counting fact that isn't held, with its time: the fold of the
    /// fact (§13). The book's reporting currency is used by every fact that names an asset.
    pub uses: Vec<(&'a AssetId, Timestamp)>,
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

/// The facts a reference names: its event, intake, spend or a link's sides.
fn references(body: &Body) -> Vec<&FactId> {
    match body {
        Body::TransferLink { out, into } => vec![out, into],
        Body::LotSelect { spend, .. } => vec![spend],
        Body::BasisDeclaration { intake, .. } => vec![intake],
        Body::PriceObservation { for_event, .. } | Body::Fee { for_event, .. } => {
            for_event.iter().collect()
        }
        _ => Vec::new(),
    }
}

/// A counting close: its period's end, and when it was recorded.
struct Close<'a> {
    end: &'a Timestamp,
    at: &'a Timestamp,
}

struct Reviewer<'a, 'f> {
    facts: &'f BTreeMap<&'a FactId, &'a Fact>,
    /// Each aliased asset's component (§5): an asset is used when any asset it may be merged with
    /// is. An asset no alias names is its own.
    class: &'f BTreeMap<&'a AssetId, &'a AssetId>,
    /// component → the counting facts naming one of its assets (infos and aliases aside).
    users: BTreeMap<&'a AssetId, Vec<&'a FactId>>,
    /// Every counting fact naming an asset: the book's reporting currency is used by all of them.
    any: Vec<&'a FactId>,
    currency: &'a AssetId,
    /// Each component's first use before a checkpoint's cut: a resume doesn't receive those facts.
    prior: BTreeMap<&'f AssetId, Timestamp>,
    first: BTreeMap<&'a AssetId, Option<Timestamp>>,
    recorded: &'a BTreeMap<FactId, Timestamp>,
    closes: Vec<Close<'a>>,
    /// event → the counting references naming it.
    naming: BTreeMap<&'a FactId, Vec<&'a FactId>>,
    /// fact → when the earliest counting dismissal of it was recorded.
    dismissed: BTreeMap<&'a FactId, &'a Timestamp>,
    status: BTreeMap<&'a FactId, Status>,
    visiting: BTreeSet<&'a FactId>,
}

impl<'a> Reviewer<'a, '_> {
    /// The earliest time a fact changes the books (`None`: it changes no money). An event changes
    /// them from its time, a joined fee from its event's; a reference from the earliest of its own
    /// time and the folds of what it names (a carried target: where it's carried to); a retraction
    /// from what withdrawing its target changes. An event a reference names also changes what
    /// the books say at the reference and the other facts it names (a link's other side: whether
    /// it's left tracking), so it changes them from the earliest of their times too, whatever
    /// their standing: no event's standing depends on another's.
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
            // An account's info changes no money while every kind folds alike (§6).
            Body::PeriodDefinition { .. }
            | Body::PeriodClose { .. }
            | Body::Dismiss { .. }
            | Body::BalanceSnapshot { .. }
            | Body::AccountInfo { .. } => {
                return None;
            }
            // An asset's scale, and an alias, hold for the whole history: they change the books
            // from the first use of anything they touch (§5).
            Body::AssetInfo { asset, .. } | Body::AssetAlias { asset, .. } => {
                return self.first_use(asset);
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
        if event(&fact.body) {
            for &r in self.naming.get(id).into_iter().flatten() {
                let reference = self.facts[r];
                earliest(Some(reference.occurred_at.clone()), &mut reach);
                for other in references(&reference.body) {
                    if let Some(o) = self.facts.get(other) {
                        earliest(Some(o.occurred_at.clone()), &mut reach);
                    }
                }
            }
        }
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

    /// When an asset is first used in the books: the earliest fold of a counting fact naming it,
    /// or an asset of its component, that isn't held (a held fact is computed as if absent), or
    /// before a checkpoint's cut. The book's reporting currency is used by every fact that names
    /// an asset.
    fn first_use(&mut self, asset: &'a AssetId) -> Option<Timestamp> {
        let asset = class_of(self.class, asset);
        if let Some(t) = self.first.get(asset) {
            return t.clone();
        }
        let users = if asset == class_of(self.class, self.currency) {
            self.any.clone()
        } else {
            self.users.get(asset).cloned().unwrap_or_default()
        };
        let mut first = self.prior.get(asset).cloned();
        for user in users {
            let status = self.status(user);
            if let Some(at) = use_time(self.facts, user, &status)
                && first.as_ref().is_none_or(|f| &at < f)
            {
                first = Some(at);
            }
        }
        self.first.insert(asset, first.clone());
        first
    }

    fn effective(&self, id: &FactId) -> Timestamp {
        effective(self.facts, id)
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
        // Never before its own time: an event late only through what names it is after the end.
        let own = &self.facts[id].occurred_at;
        let at = holding
            .into_iter()
            .chain(after)
            .chain([own])
            .max()
            .expect("held by one");
        Status::Carried(at.clone())
    }
}

/// An asset's component under the aliases: itself when no alias names it.
fn class_of<'a>(class: &BTreeMap<&'a AssetId, &'a AssetId>, asset: &'a AssetId) -> &'a AssetId {
    class.get(asset).copied().unwrap_or(asset)
}

/// A fact's own time in the fold: an election's is its period's start.
fn effective(facts: &BTreeMap<&FactId, &Fact>, id: &FactId) -> Timestamp {
    let fact = facts[id];
    let period = match &fact.body {
        Body::MethodElection { from_period, .. } | Body::ReportingCurrency { from_period, .. } => {
            from_period
        }
        Body::FilingElection { period, .. } => period,
        _ => return fact.occurred_at.clone(),
    };
    match facts.get(period).map(|p| &p.body) {
        Some(Body::PeriodDefinition { start, .. }) => start.clone(),
        _ => fact.occurred_at.clone(),
    }
}

/// When a fact uses the assets it names: where it's folded, unless it's computed as if absent.
fn use_time(facts: &BTreeMap<&FactId, &Fact>, id: &FactId, status: &Status) -> Option<Timestamp> {
    match status {
        Status::OnTime => Some(effective(facts, id)),
        Status::Carried(at) => Some(at.clone()),
        Status::Held | Status::LeftOut => None,
    }
}

/// Reviews every fact against the counting closes. `counts` is each fact's standing under the
/// retractions; closes, dismissals and periods are never held, so it doesn't depend on this.
/// `currency` is the book's reporting currency, `prior` each asset's first use before a
/// checkpoint's cut, and `class` each aliased asset's component (`alias::components`).
pub(crate) fn review<'a>(
    facts: &BTreeMap<&'a FactId, &'a Fact>,
    counts: impl Fn(&FactId) -> bool,
    recorded: &'a BTreeMap<FactId, Timestamp>,
    currency: &'a AssetId,
    prior: &BTreeMap<AssetId, Timestamp>,
    class: &BTreeMap<&'a AssetId, &'a AssetId>,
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
    let mut naming: BTreeMap<&FactId, Vec<&FactId>> = BTreeMap::new();
    for fact in facts.values().filter(|f| counts(&f.id)) {
        for target in references(&fact.body) {
            if let Some(t) = facts.get(target) {
                naming.entry(&t.id).or_default().push(&fact.id);
            }
        }
    }
    let mut users: BTreeMap<&AssetId, Vec<&FactId>> = BTreeMap::new();
    let mut any = Vec::new();
    for &fact in facts.values().filter(|f| counts(&f.id)) {
        if matches!(fact.body, Body::AssetInfo { .. } | Body::AssetAlias { .. }) {
            continue;
        }
        let named = fact.assets();
        if !named.is_empty() {
            any.push(&fact.id);
        }
        for asset in named {
            users
                .entry(class_of(class, asset))
                .or_default()
                .push(&fact.id);
        }
    }
    // Every use, once each fact's standing is known.
    let uses = |status: &dyn Fn(&FactId) -> Status| {
        let mut out = Vec::new();
        for &id in &any {
            if let Some(at) = use_time(facts, id, &status(id)) {
                for asset in facts[id].assets().into_iter().chain([currency]) {
                    out.push((asset, at.clone()));
                }
            }
        }
        out
    };
    if closes.is_empty() {
        result.uses = uses(&|_| Status::OnTime);
        return result;
    }
    // A checkpoint's first uses, by component: the earliest of any asset in it.
    let mut first_before: BTreeMap<&AssetId, Timestamp> = BTreeMap::new();
    for (asset, at) in prior {
        let c = class.get(asset).copied().unwrap_or(asset);
        let first = first_before.entry(c).or_insert_with(|| at.clone());
        if at < first {
            *first = at.clone();
        }
    }
    let mut reviewer = Reviewer {
        facts,
        class,
        users,
        any: any.clone(),
        currency,
        prior: first_before,
        first: BTreeMap::new(),
        recorded,
        closes,
        naming,
        dismissed,
        status: BTreeMap::new(),
        visiting: BTreeSet::new(),
    };
    for &id in facts.keys() {
        reviewer.status(id);
    }
    result.uses = uses(&|id| reviewer.status.get(id).cloned().unwrap_or(Status::OnTime));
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
