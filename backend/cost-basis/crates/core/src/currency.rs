//! A change of reporting currency (spec §10.1): every open cost is converted at one rate, the
//! one observed for the election, as of the start of the period it names.
//!
//! The new currency's own holdings can't be converted: a reporting-currency node's cost is its
//! quantity (§6). What they cost in the old currency and what they're worth at the switch differ
//! by the gain on holding them, so they're realized at the switch, in the old currency, and
//! reopened at their quantity, one node per origin, named by the election. Everything else keeps
//! its identity: only its cost is restated.

use crate::fact::{AssetId, FactId};
use crate::model::{Diagnostic, DiagnosticKind, Holding, NodeId, Scope, Severity};
use crate::number::{Cost, units_value};
use crate::plan::{Holdings, Lot, RawRealization, State, Transit};
use crate::price::Priced;
use num_bigint::BigInt;
use num_rational::BigRational;
use num_traits::{Signed, Zero};

/// What the switch produced: the realizations of the new currency's holdings (in the old
/// currency) and the diagnostics.
#[derive(Default)]
pub(crate) struct Switched {
    pub realizations: Vec<RawRealization>,
    pub diagnostics: Vec<Diagnostic>,
}

/// Switches `state` to the reporting currency `to`, as the event `event`. `rate` is what one
/// whole unit of the old currency is worth in the new one; `arriving` gives the scope a transit
/// is on its way to. Switching to the currency in force changes nothing. Without a rate, every
/// converted cost is unknown (`missing_price`, raised only when something is held), while the
/// new currency's holdings still cost their quantity.
pub(crate) fn switch(
    state: &mut State,
    event: &FactId,
    to: &AssetId,
    rate: Priced,
    arriving: impl Fn(&FactId) -> Scope,
) -> Switched {
    let old = state.reporting_currency.clone();
    let mut out = Switched::default();
    if &old == to {
        return out;
    }
    let (rate, by_user) = match rate {
        Priced::Known { value, by_user } => (Some(value), by_user),
        unpriced => {
            let holds = state.holdings.iter().any(|(scope, h)| {
                !state.blocked.contains(scope)
                    && match h {
                        Holdings::Lots(lots) => !lots.is_empty(),
                        Holdings::Pool(pool) => pool.qty.is_positive(),
                    }
            }) || state
                .transit
                .values()
                .any(|t| matches!(t, Transit::Groups(g) if !g.is_empty()));
            if holds {
                if let Priced::Conflicting(ids) = unpriced {
                    out.diagnostics.extend(ids.into_iter().map(|id| Diagnostic {
                        kind: DiagnosticKind::ConflictingPrices,
                        severity: Severity::Error,
                        at: id,
                        scope: None,
                        qty: None,
                    }));
                }
                out.diagnostics.push(Diagnostic {
                    kind: DiagnosticKind::MissingPrice,
                    severity: Severity::Error,
                    at: event.clone(),
                    scope: None,
                    qty: None,
                });
            }
            (None, false)
        }
    };
    state.reporting_currency = to.clone();
    let scale = state.scales[to];
    let worth = |qty: &BigInt| units_value(qty, scale);
    let convert = |cost: &Cost| -> Cost { Some(cost.as_ref()? * rate.as_ref()?) };
    let realize = |scope: Scope, edges: Vec<(Holding, BigInt, Cost)>| {
        let qty: BigInt = edges.iter().map(|(_, q, _)| q).sum();
        let basis = edges
            .iter()
            .try_fold(BigRational::zero(), |acc, (_, _, c)| {
                Some(acc + c.as_ref()?)
            });
        RawRealization {
            event: event.clone(),
            scope,
            currency: old.clone(),
            proceeds: rate.as_ref().map(|r| worth(&qty) / r),
            override_valued: by_user,
            qty,
            basis,
            edges,
        }
    };

    for (scope, holdings) in state.holdings.iter_mut() {
        if state.blocked.contains(scope) {
            continue; // nothing reads a blocked scope again
        }
        let new = &scope.asset == to;
        match holdings {
            Holdings::Lots(lots) if new => {
                if lots.is_empty() {
                    continue;
                }
                lots.sort_by(|a, b| a.fifo_key().cmp(&b.fifo_key()));
                let edges = lots
                    .iter()
                    .map(|l| (Holding::Node(l.id.clone()), l.qty.clone(), l.cost.clone()))
                    .collect();
                let mut reopened: Vec<Lot> = Vec::new();
                for lot in lots.drain(..) {
                    match reopened.iter_mut().find(|r| r.id.origin == lot.id.origin) {
                        Some(r) => {
                            r.qty += lot.qty;
                            r.acquired_at = r.acquired_at.clone().min(lot.acquired_at);
                            r.seq = r.seq.min(lot.seq);
                        }
                        None => reopened.push(Lot {
                            id: NodeId {
                                origin: lot.id.origin,
                                event: Some(event.clone()),
                            },
                            qty: lot.qty,
                            cost: None,
                            acquired_at: lot.acquired_at,
                            seq: lot.seq,
                        }),
                    }
                }
                for r in &mut reopened {
                    r.cost = Some(worth(&r.qty));
                }
                *lots = reopened;
                out.realizations.push(realize(scope.clone(), edges));
            }
            Holdings::Pool(pool) if new => {
                if !pool.qty.is_positive() {
                    continue;
                }
                let state_id = pool.state.clone().expect("a non-empty pool has a state");
                let edges = vec![(Holding::Pool(state_id), pool.qty.clone(), pool.cost.clone())];
                pool.cost = Some(worth(&pool.qty));
                pool.state = Some(event.clone());
                out.realizations.push(realize(scope.clone(), edges));
            }
            Holdings::Lots(lots) => {
                for lot in lots {
                    lot.cost = convert(&lot.cost);
                }
            }
            // An empty pool's cost is exactly 0, in any currency (§8.1).
            Holdings::Pool(pool) => {
                if pool.qty.is_positive() {
                    pool.cost = convert(&pool.cost);
                }
            }
        }
    }

    for (into, transit) in state.transit.iter_mut() {
        let Transit::Groups(groups) = transit else {
            continue;
        };
        if groups.is_empty() {
            continue;
        }
        let scope = arriving(into);
        if &scope.asset == to {
            let edges = groups
                .iter()
                .map(|g| {
                    let from = Holding::Transit {
                        into: into.clone(),
                        origin: g.origin.clone(),
                    };
                    (from, g.qty.clone(), g.cost.clone())
                })
                .collect();
            for g in groups.iter_mut() {
                g.cost = Some(worth(&g.qty));
            }
            out.realizations.push(realize(scope, edges));
        } else {
            for g in groups.iter_mut() {
                g.cost = convert(&g.cost);
            }
        }
    }
    out
}
