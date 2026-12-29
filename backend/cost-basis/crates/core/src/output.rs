//! Turns the fold's exact results into the engine's output (spec §15, §16): every money value
//! exact and rounded to its currency's minor unit: the reporting currency in force at the entry's
//! event (§10.1), and for open holdings the one in force at the end.

use crate::fact::{AssetId, FactId};
use crate::model::{
    ComputeResult, Diagnostic, Edge, Expense, Flow, Graph, GraphNode, Holding, Income, Money, Open,
    Part, Realization, Restated,
};
use crate::number::{allocate, pow10, round_half_even};
use crate::plan::{Holdings, IncomeEntry, RawExpense, RawGraph, RawRealization, State};
use num_rational::BigRational;
use num_traits::Signed;

/// What the fold produced, in fold order.
pub(crate) struct Folded {
    pub realizations: Vec<RawRealization>,
    pub income: Vec<(FactId, AssetId, IncomeEntry)>,
    pub expenses: Vec<RawExpense>,
    pub reconciliation: Vec<crate::model::Reconciliation>,
    pub diagnostics: Vec<Diagnostic>,
    pub filing: Vec<FactId>,
    /// With `output: full`.
    pub graph: Option<RawGraph>,
}

pub(crate) fn result(
    state: &State,
    folded: Folded,
    checkpoint: crate::checkpoint::Checkpoint,
    aliases: std::collections::BTreeMap<AssetId, AssetId>,
) -> ComputeResult {
    let Folded {
        realizations: raws,
        income,
        expenses,
        reconciliation,
        diagnostics,
        filing,
        graph,
    } = folded;
    let in_currency = |currency: &AssetId| {
        let scale = state.scale(currency);
        move |exact: &BigRational| Money {
            exact: exact.clone(),
            rounded: round_half_even(exact, scale),
        }
    };

    let realizations = raws
        .into_iter()
        .map(|raw| {
            let scale = state.scale(&raw.currency);
            let money = in_currency(&raw.currency);
            let minor = BigRational::from_integer(pow10(scale));
            let proceeds = raw.proceeds.as_ref().map(money);
            let basis = raw.basis.as_ref().map(money);
            let known: Option<Vec<&BigRational>> =
                raw.edges.iter().map(|(_, _, c)| c.as_ref()).collect();
            // Rounded edge costs sum exactly to the rounded basis (§16).
            let rounded = match (&basis, known) {
                (Some(b), Some(costs)) => {
                    let parts: Vec<BigRational> = costs.iter().map(|c| *c * &minor).collect();
                    allocate(&b.rounded, &parts).into_iter().map(Some).collect()
                }
                _ => raw
                    .edges
                    .iter()
                    .map(|(_, _, c)| c.as_ref().map(|c| round_half_even(c, scale)))
                    .collect::<Vec<_>>(),
            };
            let edges = raw
                .edges
                .into_iter()
                .zip(rounded)
                .map(|((from, qty, cost), rounded)| Edge {
                    from,
                    qty,
                    cost: cost
                        .zip(rounded)
                        .map(|(exact, rounded)| Money { exact, rounded }),
                })
                .collect();
            let gain = match (&proceeds, &basis) {
                (Some(p), Some(b)) => Some(&p.rounded - &b.rounded),
                _ => None,
            };
            Realization {
                incomplete: gain.is_none(),
                override_valued: raw.override_valued,
                event: raw.event,
                scope: raw.scope,
                currency: raw.currency,
                qty: raw.qty,
                proceeds,
                basis,
                gain,
                edges,
            }
        })
        .collect();

    let income = income
        .into_iter()
        .map(|(event, currency, i)| Income {
            event,
            scope: i.scope,
            value: i.value.as_ref().map(in_currency(&currency)),
            currency,
            qty: i.qty,
            kind: i.kind,
            accrued_at: i.accrued_at,
            override_valued: i.override_valued,
        })
        .collect();
    let expenses = expenses
        .into_iter()
        .map(|e| Expense {
            cost: e.cost.as_ref().map(in_currency(&e.currency)),
            event: e.event,
            scope: e.scope,
            currency: e.currency,
            qty: e.qty,
            kind: e.kind,
        })
        .collect();

    let currency = &state.reporting_currency;
    let money = in_currency(currency);
    let mut open = Vec::new();
    for (scope, holdings) in &state.holdings {
        if state.blocked.contains(scope) {
            continue;
        }
        match holdings {
            Holdings::Lots(lots) => {
                let mut lots: Vec<_> = lots.iter().collect();
                lots.sort_by(|a, b| a.fifo_key().cmp(&b.fifo_key()));
                open.extend(lots.into_iter().map(|lot| Open {
                    holding: Holding::Node(lot.id.clone()),
                    scope: scope.clone(),
                    currency: currency.clone(),
                    qty: lot.qty.clone(),
                    cost: lot.cost.as_ref().map(money),
                    acquired_at: Some(lot.acquired_at.clone()),
                }));
            }
            Holdings::Pool(pool) if pool.qty.is_positive() => open.push(Open {
                holding: Holding::Pool(pool.state.clone().expect("a non-empty pool has a state")),
                scope: scope.clone(),
                currency: currency.clone(),
                qty: pool.qty.clone(),
                cost: pool.cost.as_ref().map(money),
                acquired_at: None,
            }),
            Holdings::Pool(_) => {}
        }
    }

    // Each graph cost is rounded on its own, in its currency: exact costs add up (§7.2), rounded
    // ones needn't.
    let graph = graph.map(|g| {
        let round = |currency: &AssetId, cost: &Option<BigRational>| {
            cost.as_ref().map(in_currency(currency))
        };
        Graph {
            nodes: g
                .nodes
                .into_iter()
                .map(|n| GraphNode {
                    cost: round(&n.currency, &n.cost),
                    event: n.event,
                    scope: n.scope,
                    holding: n.holding,
                    qty: n.qty,
                    currency: n.currency,
                    acquired_at: n.acquired_at,
                    parent: n.parent,
                })
                .collect(),
            flows: g
                .flows
                .into_iter()
                .map(|f| Flow {
                    to: f
                        .to
                        .into_iter()
                        .map(|(to, cost)| Part {
                            to,
                            cost: round(&f.currency, &cost),
                        })
                        .collect(),
                    event: f.event,
                    scope: f.scope,
                    from: f.from,
                    qty: f.qty,
                    currency: f.currency,
                })
                .collect(),
            restated: g
                .restated
                .into_iter()
                .map(|r| Restated {
                    cost: round(&r.currency, &r.cost),
                    event: r.event,
                    scope: r.scope,
                    holding: r.holding,
                    currency: r.currency,
                })
                .collect(),
        }
    });

    ComputeResult {
        graph,
        realizations,
        income,
        expenses,
        open,
        reconciliation,
        diagnostics,
        filing,
        scales: state.scales.clone(),
        aliases,
        checkpoint,
    }
}
