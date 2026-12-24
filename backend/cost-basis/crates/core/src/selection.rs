//! Spec ID choices (spec §8.2): every `LotSelect`, checked once before the fold and indexed by the
//! spend it's for. Only Spec ID books read them.

use crate::fact::{AssetId, Body, Fact, FactId};
use crate::fee::Fees;
use crate::model::{Diagnostic, DiagnosticKind, Severity};
use crate::number::to_units;
use num_bigint::BigInt;
use std::collections::{BTreeMap, BTreeSet};

/// The choice for one spend.
#[derive(Debug)]
pub(crate) enum Selection {
    /// Per asset spent: origin → base units, duplicates merged.
    Valid(BTreeMap<AssetId, BTreeMap<FactId, BigInt>>),
    /// The spend's selection can't be used: it names an asset the spend doesn't spend from, or
    /// several selections name the spend.
    Broken,
}

#[derive(Debug, Default)]
pub(crate) struct Selections {
    pub by_spend: BTreeMap<FactId, Selection>,
    /// Diagnostics about `LotSelect` facts, raised when they're folded.
    pub problems: BTreeMap<FactId, Diagnostic>,
}

impl Selections {
    /// The selection for `spend` in `asset`: `None` when there is none, `Some(None)` when the
    /// spend's selection is broken, `Some(Some(origins))` otherwise. A valid selection with no
    /// entry for the asset is no selection for it.
    pub fn get(
        &self,
        spend: &FactId,
        asset: &AssetId,
    ) -> Option<Option<&BTreeMap<FactId, BigInt>>> {
        match self.by_spend.get(spend)? {
            Selection::Broken => Some(None),
            Selection::Valid(assets) => assets.get(asset).map(Some),
        }
    }
}

/// The assets a fact can spend from: an exchange's give side and fee (and its get side when the
/// fee is taken from it, which can exceed what arrives), a transfer out's asset, a fee paid on
/// its own, an expense's, a slash's or a negative adjustment's asset, and the assets of the fees
/// paid as part of an exchange or a transfer out (§9.4).
fn spent_assets<'a>(fact: &'a Fact, fees: &'a Fees) -> Option<BTreeSet<&'a AssetId>> {
    let mut assets = match &fact.body {
        Body::Exchange(x) => {
            let mut assets = BTreeSet::from([&x.give.asset]);
            if let Some(fee) = &x.fee {
                assets.insert(&fee.asset);
            }
            assets
        }
        Body::TransferOut(t) => BTreeSet::from([&t.asset]),
        Body::Fee { asset, .. } if !fees.joined.contains(&fact.id) => BTreeSet::from([asset]),
        Body::Expense { asset, .. } | Body::Slash { asset, .. } => BTreeSet::from([asset]),
        Body::Adjustment {
            asset,
            delta: crate::fact::Delta {
                increase: false, ..
            },
            ..
        } => BTreeSet::from([asset]),
        _ => return None,
    };
    let joined = fees.by_event.get(&fact.id).into_iter().flatten();
    assets.extend(joined.map(|(scope, _)| &scope.asset));
    Some(assets)
}

pub(crate) fn selections(
    facts: &BTreeMap<&FactId, &Fact>,
    fees: &Fees,
    scales: &BTreeMap<AssetId, u32>,
) -> Selections {
    let problem = |kind, at: &FactId| Diagnostic {
        kind,
        severity: Severity::Error,
        at: at.clone(),
        scope: None,
        qty: None,
    };
    let mut result = Selections::default();
    let mut by_spend: BTreeMap<&FactId, Vec<&Fact>> = BTreeMap::new();
    for fact in facts.values() {
        let Body::LotSelect { spend, .. } = &fact.body else {
            continue;
        };
        if facts
            .get(spend)
            .and_then(|s| spent_assets(s, fees))
            .is_some()
        {
            by_spend.entry(spend).or_default().push(fact);
        } else {
            // Nothing spends, so nothing is blocked: the selection itself is the problem.
            result.problems.insert(
                fact.id.clone(),
                problem(DiagnosticKind::InvalidSelection, &fact.id),
            );
        }
    }
    for (spend, selects) in by_spend {
        if selects.len() > 1 {
            for s in &selects {
                result.problems.insert(
                    s.id.clone(),
                    problem(DiagnosticKind::ConflictingSelections, &s.id),
                );
            }
            result.by_spend.insert(spend.clone(), Selection::Broken);
            continue;
        }
        let select = selects[0];
        let Body::LotSelect { selections, .. } = &select.body else {
            unreachable!("grouped LotSelects");
        };
        let allowed = spent_assets(facts[spend], fees).expect("a spending fact");
        if selections.iter().any(|s| !allowed.contains(&s.asset)) {
            result.problems.insert(
                select.id.clone(),
                problem(DiagnosticKind::InvalidSelection, &select.id),
            );
            result.by_spend.insert(spend.clone(), Selection::Broken);
            continue;
        }
        let mut merged: BTreeMap<AssetId, BTreeMap<FactId, BigInt>> = BTreeMap::new();
        for s in selections {
            let units = to_units(&s.qty, scales[&s.asset]).expect("validated before the fold");
            *merged
                .entry(s.asset.clone())
                .or_default()
                .entry(s.origin.clone())
                .or_default() += units;
        }
        result
            .by_spend
            .insert(spend.clone(), Selection::Valid(merged));
    }
    result
}
