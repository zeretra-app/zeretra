//! Reconciliation (spec §12): the balance the facts state, by scope, and the comparison of each
//! `BalanceSnapshot` with it.
//!
//! The balance is what the folded facts move into and out of a scope, as they state it: the same
//! in every book and method, known in a blocked scope, and negative when more left than came in
//! (a shortfall), so a snapshot's difference is exactly what's unexplained.
//!
//! Beside it, what's held: the same changes, never below zero (a spend beyond it is a shortfall).
//! It's what every method's lots hold in a scope that isn't blocked, since a shortfall's size
//! doesn't depend on which lots are spent, and it's what a reorganization replaces.

use crate::fact::{Body, Fact, FactId};
use crate::model::{
    Diagnostic, DiagnosticKind, Reconciliation, ReconciliationStatus, Scope, Severity,
};
use crate::number::to_units;
use crate::plan::State;
use crate::planner::{Ctx, issue};
use num_bigint::BigInt;
use num_traits::{Signed, Zero};
use std::collections::{BTreeMap, BTreeSet};

/// The snapshots that disagree with another of the same scope at the same time: none of them is
/// compared.
pub(crate) fn conflicts(facts: &BTreeMap<&FactId, &Fact>) -> BTreeSet<FactId> {
    let mut seen: BTreeMap<(Scope, &crate::fact::Timestamp), Vec<(&FactId, BigInt)>> =
        BTreeMap::new();
    for fact in facts.values() {
        if let Body::BalanceSnapshot { account, asset, .. } = &fact.body {
            let scope = Scope {
                account: account.clone(),
                asset: asset.clone(),
            };
            // Compared as decimals, so scale doesn't matter: "1.0" and "1" agree.
            let observed = comparable(fact);
            seen.entry((scope, &fact.occurred_at))
                .or_default()
                .push((&fact.id, observed));
        }
    }
    seen.into_values()
        .filter(|group| group.iter().any(|(_, q)| *q != group[0].1))
        .flat_map(|group| group.into_iter().map(|(id, _)| id.clone()))
        .collect()
}

/// A snapshot's quantity as an integer at a fixed, large scale, for comparing two snapshots.
fn comparable(fact: &Fact) -> BigInt {
    let Body::BalanceSnapshot { qty, negative, .. } = &fact.body else {
        unreachable!("a snapshot");
    };
    let q = to_units(qty, 100).expect("a decimal of at most 100 digits");
    if *negative { -q } else { q }
}

/// What `fact` moves into (positive) and out of (negative) each scope, as the facts state it,
/// at its fold. A fee paid as part of an event moves with the event.
pub(crate) fn moved(state: &State, ctx: &Ctx<'_>, fact: &Fact) -> Vec<(Scope, BigInt)> {
    let scope = |account: &crate::fact::AccountId, asset: &crate::fact::AssetId| Scope {
        account: account.clone(),
        asset: asset.clone(),
    };
    let units = |asset: &crate::fact::AssetId, qty: &crate::fact::Decimal| {
        to_units(qty, state.scale(asset)).expect("quantities are validated before the fold")
    };
    let joined_fees = || -> Vec<(Scope, BigInt)> {
        ctx.fees
            .by_event
            .get(&fact.id)
            .into_iter()
            .flatten()
            .map(|(s, q)| (s.clone(), -units(&s.asset, q)))
            .collect()
    };
    let signed = |d: &crate::fact::Delta, asset| {
        let q = units(asset, &d.qty);
        if d.increase { q } else { -q }
    };
    match &fact.body {
        Body::Exchange(x) => {
            let mut out = vec![
                (
                    scope(&x.account, &x.give.asset),
                    -units(&x.give.asset, &x.give.qty),
                ),
                (
                    scope(&x.account, &x.get.asset),
                    units(&x.get.asset, &x.get.qty),
                ),
            ];
            if let Some(fee) = &x.fee {
                out.push((scope(&x.account, &fee.asset), -units(&fee.asset, &fee.qty)));
            }
            out.extend(joined_fees());
            out
        }
        Body::TransferOut(t) => {
            let mut out = vec![(scope(&t.account, &t.asset), -units(&t.asset, &t.qty))];
            out.extend(joined_fees());
            out
        }
        Body::TransferIn(t) => vec![(scope(&t.account, &t.asset), units(&t.asset, &t.qty))],
        Body::Fee {
            account,
            asset,
            qty,
            ..
        } if !ctx.fees.joined.contains(&fact.id) => {
            vec![(scope(account, asset), -units(asset, qty))]
        }
        Body::Expense {
            account,
            asset,
            qty,
            ..
        }
        | Body::Slash {
            account,
            asset,
            qty,
        } => vec![(scope(account, asset), -units(asset, qty))],
        Body::Income {
            account,
            asset,
            qty,
            ..
        }
        | Body::OpeningBalance {
            account,
            asset,
            qty,
            ..
        } => vec![(scope(account, asset), units(asset, qty))],
        Body::Rebase {
            account,
            asset,
            delta,
            ..
        }
        | Body::Adjustment {
            account,
            asset,
            delta,
            ..
        } => vec![(scope(account, asset), signed(delta, asset))],
        // What's held is replaced, in every book: what the fold reorganizes where it can.
        Body::Reorganization {
            from,
            outputs,
            cash,
        } => {
            let mut out = Vec::new();
            for (s, b) in state.balances.iter().filter(|(s, _)| &s.asset == from) {
                let q = b.held.clone();
                if !q.is_positive() {
                    continue;
                }
                out.push((s.clone(), -q.clone()));
                for o in outputs.iter().chain(cash) {
                    let (issued, _) = issue(state, from, &q, o);
                    out.push((scope(&s.account, &o.asset), issued));
                }
            }
            out
        }
        _ => Vec::new(),
    }
}

/// Adds what a fact moved to the balances: per scope, what it moved in all (a fill's fee is
/// taken with its give side, or from what arrives, as the fold takes it), and what's held never
/// below zero.
pub(crate) fn apply(state: &mut State, moved: Vec<(Scope, BigInt)>) {
    let mut net: BTreeMap<Scope, BigInt> = BTreeMap::new();
    for (scope, qty) in moved {
        *net.entry(scope).or_default() += qty;
    }
    for (scope, qty) in net {
        let b = state.balances.entry(scope.clone()).or_default();
        b.stated += &qty;
        b.held = (&b.held + &qty).max(BigInt::zero());
        // Absent is zero: a scope back at zero keeps no entry, however it got there.
        if b.stated.is_zero() && b.held.is_zero() {
            state.balances.remove(&scope);
        }
    }
}

/// Compares a snapshot with the balance the facts state at it.
pub(crate) fn compare(
    state: &State,
    fact: &Fact,
    conflicting: &BTreeSet<FactId>,
) -> (Reconciliation, Option<Diagnostic>) {
    let Body::BalanceSnapshot {
        account,
        asset,
        qty,
        negative,
    } = &fact.body
    else {
        unreachable!("a snapshot");
    };
    let scope = Scope {
        account: account.clone(),
        asset: asset.clone(),
    };
    let q = to_units(qty, state.scale(asset)).expect("quantities are validated before the fold");
    let observed = if *negative { -q } else { q };
    let computed = state
        .balances
        .get(&scope)
        .map(|b| b.stated.clone())
        .unwrap_or_default();
    let (status, kind) = if conflicting.contains(&fact.id) {
        (
            ReconciliationStatus::Conflicting,
            Some(DiagnosticKind::ConflictingSnapshots),
        )
    } else if observed == computed {
        (ReconciliationStatus::Matched, None)
    } else {
        (
            ReconciliationStatus::Differs,
            Some(DiagnosticKind::UnexplainedBalanceChange),
        )
    };
    let diagnostic = kind.map(|kind| Diagnostic {
        kind,
        severity: Severity::Warning,
        at: fact.id.clone(),
        scope: Some(scope.clone()),
        qty: (kind == DiagnosticKind::UnexplainedBalanceChange)
            .then(|| (&observed - &computed).abs()),
    });
    (
        Reconciliation {
            snapshot: fact.id.clone(),
            scope,
            observed,
            computed,
            status,
        },
        diagnostic,
    )
}
