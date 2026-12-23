//! The cost-basis engine's pure core (`docs/cost-basis-model.md`).
//!
//! A deterministic function from facts and a book to lots, realizations and diagnostics. It does
//! no I/O and reads no clock: the same facts, book and engine version always give the same output,
//! IDs included.
//!
//! The fold: facts are ordered (§4); for each, a planner reads the state and returns a plan
//! (§10); the core validates the plan and applies it, computing every cost itself so quantity and
//! cost are conserved by construction (§7.2); the result is rounded only at output (§16).

mod checkpoint;
mod declaration;
mod fact;
mod fee;
mod model;
mod number;
mod order;
mod output;
mod period;
mod plan;
mod planner;
mod price;
mod retract;
mod selection;

pub use checkpoint::{
    Checkpoint, CheckpointElection, CheckpointLot, CheckpointPool, CheckpointPoolPart,
    CheckpointTransit, TransitPart, facts_to_resume,
};
pub use fact::{
    AccountId, Amount, AssetId, Body, Decimal, Exchange, ExchangeKind, ExpenseKind, Fact, FactId,
    IncomeKind, Observer, PeriodKind, Selected, Sequence, Timestamp, Transfer,
};
pub use model::{
    Book, ComputeRequest, ComputeResult, Diagnostic, DiagnosticKind, Edge, Expense, Holding,
    Income, InputError, Method, Money, NodeId, Open, Origin, Realization, Scope, Severity,
};
pub use num_bigint::{BigInt, Sign};
pub use num_rational::BigRational;
pub use number::{pow10, to_units};

use std::collections::{BTreeMap, BTreeSet};

/// This engine's version, recorded in every result's provenance.
pub const ENGINE_VERSION: &str = env!("CARGO_PKG_VERSION");

/// The only regime this engine has: neutral planners, half-even rounding.
pub const NEUTRAL: &str = "neutral";

/// Computes a book from facts. Input the engine can't fully understand is refused as a whole,
/// with every problem found: no partial result is ever produced from it (§3.3).
pub fn compute(request: &ComputeRequest) -> Result<ComputeResult, Vec<InputError>> {
    let facts = validate(request)?;
    let links = order::links(&facts);
    let ordered = order::order(&facts, &links);
    let mut state = plan::State {
        book_method: request.book.method,
        elections: BTreeMap::new(),
        reporting_currency: request.book.reporting_currency.clone(),
        scales: request.assets.clone(),
        holdings: BTreeMap::new(),
        blocked: BTreeSet::new(),
        transit: BTreeMap::new(),
    };
    // Selections matter wherever Spec ID can be in force: the book's method, or an election's.
    let spec_id = request.book.method == Method::SpecId
        || facts.values().any(|f| {
            matches!(
                &f.body,
                Body::MethodElection {
                    method: Method::SpecId,
                    from_period,
                    ..
                } if facts.contains_key(from_period)
            )
        })
        || request
            .checkpoint
            .as_ref()
            .is_some_and(|c| c.elections.iter().any(|e| e.method == Method::SpecId));
    let fees = fee::fees(&facts);
    let selections = if spec_id {
        selection::selections(&facts, &fees, &request.assets)
    } else {
        selection::Selections::default()
    };
    let periods = period::periods(&ordered);
    let declarations = declaration::declarations(&facts, &links, &request.assets);
    let prices = price::prices(&facts);
    let ctx = planner::Ctx {
        facts: &facts,
        links: &links,
        selections: &selections,
        periods: &periods,
        declarations: &declarations,
        prices: &prices,
        fees: &fees,
    };
    let start = request.checkpoint.as_ref().and_then(|c| c.cut.clone());
    let mut next_seq = 0;
    if let Some(c) = &request.checkpoint {
        checkpoint::restore(&mut state, c);
        next_seq = c.next_seq;
    }
    let mut cut = start.clone();
    let mut realizations = Vec::new();
    let mut income = Vec::new();
    let mut expenses = Vec::new();
    let mut diagnostics = Vec::new();
    for (fact, at) in ordered {
        if start.as_ref().is_some_and(|s| at <= s) {
            continue; // folded before the checkpoint: here only as a reference
        }
        if request.as_of.as_ref().is_some_and(|a| at > a) {
            break; // effective times are in order
        }
        cut = Some(at.clone());
        let seq = next_seq;
        next_seq += 1;
        if let Body::MethodElection {
            account,
            asset,
            method,
            from_period,
        } = &fact.body
        {
            if !facts.contains_key(from_period) {
                // Its period was withdrawn: the election has no effect (§8.3).
                diagnostics.push(Diagnostic {
                    kind: DiagnosticKind::InvalidElection,
                    severity: Severity::Error,
                    at: fact.id.clone(),
                    scope: None,
                    qty: None,
                });
                continue;
            }
            let target = plan::Target {
                account: account.clone(),
                asset: asset.clone(),
            };
            plan::elect(&mut state, &fact.id, target, *method);
            continue;
        }
        let mut plan = planner::plan(&state, &ctx, fact);
        let raised = std::mem::take(&mut plan.diagnostics);
        match plan::apply(&mut state, &fact.id, seq, plan) {
            Ok(done) => {
                realizations.extend(done.realizations);
                expenses.extend(done.expenses);
                income.extend(done.income.map(|i| (fact.id.clone(), i)));
                diagnostics.extend(raised);
            }
            Err(why) => {
                // The neutral planners never produce an invalid plan: a failure here is a bug.
                debug_assert!(false, "invalid plan for {}: {why}", fact.id);
                diagnostics.push(Diagnostic {
                    kind: DiagnosticKind::RegimeViolation,
                    severity: Severity::Error,
                    at: fact.id.clone(),
                    scope: None,
                    qty: None,
                });
            }
        }
    }
    let checkpoint = checkpoint::snapshot(&state, &request.book, cut, next_seq);
    Ok(output::result(
        &state,
        realizations,
        income,
        expenses,
        diagnostics,
        checkpoint,
    ))
}

/// Checks what the fold relies on: a known regime, unique fact IDs, retractions that resolve, and
/// for every fact that counts: every asset known, every quantity representable in its asset's
/// scale (§5), carry-over exchanges that change asset, and elections naming fiscal periods.
/// Returns the facts that count, without the retractions: a withdrawn fact is never read again.
fn validate(request: &ComputeRequest) -> Result<BTreeMap<&FactId, &Fact>, Vec<InputError>> {
    let mut errors = Vec::new();
    let mut error = |at: Option<&FactId>, message: String| {
        errors.push(InputError {
            at: at.cloned(),
            message,
        })
    };
    if request.book.regime != NEUTRAL {
        error(None, format!("unknown regime {:?}", request.book.regime));
    }
    if !request
        .assets
        .contains_key(&request.book.reporting_currency)
    {
        error(None, "the reporting currency isn't among the assets".into());
    }
    if let Some(c) = &request.checkpoint {
        if c.engine != ENGINE_VERSION {
            error(None, format!("the checkpoint is from engine {}", c.engine));
        }
        if c.book != request.book {
            error(None, "the checkpoint is from another book".into());
        }
        for asset in checkpoint::assets(c) {
            if !request.assets.contains_key(asset) {
                error(None, format!("the checkpoint holds unknown asset {asset}"));
            }
        }
        if let (Some(cut), Some(as_of)) = (&c.cut, &request.as_of)
            && as_of < cut
        {
            error(None, "as_of is before the checkpoint's cut".into());
        }
    }
    let mut all = BTreeMap::new();
    for fact in &request.facts {
        if all.insert(&fact.id, fact).is_some() {
            error(Some(&fact.id), "duplicate fact ID".into());
        }
    }
    // Retractions first: a withdrawn fact's content is never checked, so withdrawing it is how a
    // fact the engine refuses is corrected (§3.4).
    let retractions = retract::resolve(&all);
    for id in &retractions.cyclic {
        error(
            Some(id),
            "the retraction's standing depends on itself through a cycle".into(),
        );
    }
    let counts =
        |id: &FactId| !retractions.withdrawn.contains(id) && !retractions.cyclic.contains(id);
    for fact in &request.facts {
        if !counts(&fact.id) {
            continue;
        }
        let mut check = |asset: &AssetId, qty: Option<&Decimal>| match request.assets.get(asset) {
            None => error(Some(&fact.id), format!("unknown asset {asset}")),
            Some(&scale) => {
                if let Some(q) = qty
                    && to_units(q, scale).is_none()
                {
                    error(
                        Some(&fact.id),
                        format!("{} has more decimals than {asset}'s scale", q.as_str()),
                    );
                }
            }
        };
        match &fact.body {
            Body::Exchange(x) => {
                for amount in [Some(&x.give), Some(&x.get), x.fee.as_ref()]
                    .into_iter()
                    .flatten()
                {
                    check(&amount.asset, Some(&amount.qty));
                }
                // A valuation in another currency is converted by a price (§9.2).
                if let Some(v) = &x.valuation {
                    check(&v.asset, Some(&v.qty));
                }
                // Carrying basis from a scope into itself has no meaning.
                if x.kind != ExchangeKind::Trade && x.give.asset == x.get.asset {
                    error(
                        Some(&fact.id),
                        "a wrap or migration must change the asset".into(),
                    );
                }
            }
            Body::TransferIn(t) | Body::TransferOut(t) => check(&t.asset, Some(&t.qty)),
            Body::TransferLink { .. } => {}
            Body::LotSelect { selections, .. } => {
                for s in selections {
                    check(&s.asset, Some(&s.qty));
                }
            }
            // A period that ends before it starts has no meaning.
            Body::PeriodDefinition { start, end, .. } => {
                if end <= start {
                    error(Some(&fact.id), "a period must end after it starts".into());
                }
            }
            Body::MethodElection { asset, .. } => {
                if let Some(asset) = asset {
                    check(asset, None);
                }
            }
            Body::OpeningBalance {
                asset,
                qty,
                basis,
                acquired_at,
                ..
            } => {
                check(asset, Some(qty));
                if let Some(b) = basis {
                    check(&b.asset, Some(&b.qty));
                }
                // A lot acquired after the balance that holds it has no meaning.
                if acquired_at.as_ref().is_some_and(|a| a > &fact.occurred_at) {
                    error(
                        Some(&fact.id),
                        "an opening balance can't be acquired after it holds".into(),
                    );
                }
            }
            Body::BasisDeclaration { cost, .. } => check(&cost.asset, Some(&cost.qty)),
            Body::Income {
                asset,
                qty,
                valuation,
                ..
            } => {
                check(asset, Some(qty));
                if let Some(v) = valuation {
                    check(&v.asset, Some(&v.qty));
                }
            }
            Body::Fee { asset, qty, .. }
            | Body::Expense { asset, qty, .. }
            | Body::Slash { asset, qty, .. } => check(asset, Some(qty)),
            Body::PriceObservation { asset, quote, .. } => {
                check(asset, None);
                check(quote, None);
                // A price of an asset in itself has no meaning.
                if asset == quote {
                    error(Some(&fact.id), "a price must quote another asset".into());
                }
            }
            Body::Retract { fact: target, .. } => {
                if !all.contains_key(target) {
                    error(Some(&fact.id), format!("{target} isn't a fact"));
                }
            }
        }
    }
    // An election takes effect at a fiscal period's start; two for one target at one instant
    // would leave the method nobody's choice (§8.3).
    let mut elected = BTreeSet::new();
    for fact in all.values().filter(|f| counts(&f.id)) {
        let Body::MethodElection {
            account,
            asset,
            from_period,
            ..
        } = &fact.body
        else {
            continue;
        };
        if all.contains_key(from_period) && !counts(from_period) {
            continue; // its period was withdrawn: inert, a diagnostic in the fold
        }
        match all.get(from_period).map(|f| &f.body) {
            Some(Body::PeriodDefinition {
                start,
                kind: PeriodKind::Fiscal,
                ..
            }) => {
                if !elected.insert((account, asset, start)) {
                    error(
                        Some(&fact.id),
                        "two elections for one target take effect at one time".into(),
                    );
                }
            }
            Some(Body::PeriodDefinition { .. }) => {
                error(
                    Some(&fact.id),
                    "an election must name a fiscal period".into(),
                );
            }
            _ => error(Some(&fact.id), format!("{from_period} isn't a period")),
        }
    }
    if errors.is_empty() {
        Ok(all
            .into_iter()
            .filter(|(id, f)| counts(id) && !matches!(f.body, Body::Retract { .. }))
            .collect())
    } else {
        Err(errors)
    }
}
