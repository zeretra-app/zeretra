//! Turns the fold's exact results into the engine's output (spec §15, §16): every money value
//! exact and rounded to the reporting currency's minor unit.

use crate::fact::FactId;
use crate::model::{
    ComputeResult, Diagnostic, Edge, Expense, Holding, Income, Money, Open, Realization,
};
use crate::number::{allocate, pow10, round_half_even};
use crate::plan::{Holdings, IncomeEntry, RawExpense, RawRealization, State};
use num_rational::BigRational;
use num_traits::Signed;

pub(crate) fn result(
    state: &State,
    raws: Vec<RawRealization>,
    income: Vec<(FactId, IncomeEntry)>,
    expenses: Vec<RawExpense>,
    diagnostics: Vec<Diagnostic>,
    checkpoint: crate::checkpoint::Checkpoint,
) -> ComputeResult {
    let scale = state.scale(&state.reporting_currency);
    let money = |exact: &BigRational| Money {
        exact: exact.clone(),
        rounded: round_half_even(exact, scale),
    };
    let minor = BigRational::from_integer(pow10(scale));

    let realizations = raws
        .into_iter()
        .map(|raw| {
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
        .map(|(event, i)| Income {
            event,
            scope: i.scope,
            qty: i.qty,
            kind: i.kind,
            accrued_at: i.accrued_at,
            value: i.value.as_ref().map(money),
            override_valued: i.override_valued,
        })
        .collect();
    let expenses = expenses
        .into_iter()
        .map(|e| Expense {
            event: e.event,
            scope: e.scope,
            qty: e.qty,
            kind: e.kind,
            cost: e.cost.as_ref().map(money),
        })
        .collect();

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
                    qty: lot.qty.clone(),
                    cost: lot.cost.as_ref().map(money),
                    acquired_at: Some(lot.acquired_at.clone()),
                }));
            }
            Holdings::Pool(pool) if pool.qty.is_positive() => open.push(Open {
                holding: Holding::Pool(pool.state.clone().expect("a non-empty pool has a state")),
                scope: scope.clone(),
                qty: pool.qty.clone(),
                cost: pool.cost.as_ref().map(money),
                acquired_at: None,
            }),
            Holdings::Pool(_) => {}
        }
    }

    ComputeResult {
        realizations,
        income,
        expenses,
        open,
        diagnostics,
        checkpoint,
    }
}
