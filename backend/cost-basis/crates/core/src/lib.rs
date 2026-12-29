//! The cost-basis engine's pure core (`docs/cost-basis-model.md`).
//!
//! A deterministic function from facts and a book to lots, realizations and diagnostics. It does
//! no I/O and reads no clock: the same facts, book and engine version always give the same output,
//! IDs included.
//!
//! The fold: facts are ordered (§4); for each, a planner reads the state and returns a plan
//! (§10); the core validates the plan and applies it, computing every cost itself so quantity and
//! cost are conserved by construction (§7.2); the result is rounded only at output (§16).

mod alias;
mod balance;
mod checkpoint;
mod close;
mod currency;
mod declaration;
mod fact;
mod fee;
mod graph;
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
    Checkpoint, CheckpointAsset, CheckpointBalance, CheckpointElection, CheckpointLot,
    CheckpointPool, CheckpointPoolPart, CheckpointTransit, TransitPart, facts_to_resume,
};
pub use fact::{
    AccountId, AccountKind, Amount, AssetId, Body, Decimal, Delta, Evidence, Exchange,
    ExchangeKind, ExpenseKind, Fact, FactId, GroupId, IncomeKind, Issued, Observer, PeriodKind,
    Selected, Sequence, Timestamp, Transfer,
};
pub use graph::verify;
pub use model::{
    Book, ComputeRequest, ComputeResult, Destination, Diagnostic, DiagnosticKind, Edge, Expense,
    Flow, Graph, GraphNode, Holding, Income, InputError, Method, Money, NodeId, Open, Origin,
    Output, Part, Realization, Reconciliation, ReconciliationStatus, Restated, Scope, Severity,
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
    let mut rewritten = Vec::new();
    let Valid {
        facts,
        held,
        review,
        scales,
        aliases,
        currency,
    } = validate(request, &mut rewritten)?;
    let carried: BTreeMap<&FactId, &Timestamp> = review
        .status
        .iter()
        .filter_map(|(id, s)| match s {
            close::Status::Carried(at) => Some((*id, at)),
            _ => None,
        })
        .collect();
    let links = order::links(&facts, &carried);
    let mut reached = facts.clone();
    reached.extend(held.iter().map(|(id, f)| (*id, *f)));
    let ordered = order::order(&reached, &links, &carried);
    let mut state = plan::State {
        book_method: request.book.method,
        elections: BTreeMap::new(),
        reporting_currency: currency,
        scales: scales.clone(),
        holdings: BTreeMap::new(),
        blocked: BTreeSet::new(),
        transit: BTreeMap::new(),
        balances: BTreeMap::new(),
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
    let fees = fee::fees(&facts, &carried);
    let selections = if spec_id {
        selection::selections(&facts, &fees, &scales)
    } else {
        selection::Selections::default()
    };
    let periods = period::periods(&ordered);
    let declarations = declaration::declarations(&facts, &links, &scales);
    let prices = price::prices(&facts);
    let conflicting = balance::conflicts(&facts);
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
    let mut reconciliation = Vec::new();
    let mut diagnostics = Vec::new();
    let full = request.output == Output::Full;
    let mut graph = plan::RawGraph::default();
    let arriving = |into: &FactId| match &facts[into].body {
        Body::TransferIn(t) => Scope {
            account: t.account.clone(),
            asset: t.asset.clone(),
        },
        _ => unreachable!("transit is keyed by a transfer in"),
    };
    let record = plan::Record {
        arriving: &arriving,
    };
    for &(fact, at) in &ordered {
        if start.as_ref().is_some_and(|s| at <= s) {
            continue; // folded before the checkpoint: here only as a reference
        }
        if request.as_of.as_ref().is_some_and(|a| at > a) {
            break; // effective times are in order
        }
        cut = Some(at.clone());
        let raise = |kind| Diagnostic {
            kind,
            severity: Severity::Warning,
            at: fact.id.clone(),
            scope: None,
            qty: None,
        };
        if held.contains_key(&fact.id) {
            // Held for review (§13): computed as if absent, so it takes no fold position.
            diagnostics.push(raise(DiagnosticKind::HeldForReview));
            continue;
        }
        if let Body::PeriodClose { .. } = &fact.body {
            diagnostics.extend(review.problems.get(&fact.id).cloned());
            continue;
        }
        if let Body::BalanceSnapshot { .. } = &fact.body {
            // It observes: no fold position, since it makes no node (§12).
            let (entry, problem) = balance::compare(&state, fact, &conflicting);
            reconciliation.push(entry);
            diagnostics.extend(problem);
            continue;
        }
        if carried.contains_key(&fact.id) {
            diagnostics.push(raise(DiagnosticKind::CarriedForward));
        }
        let seq = next_seq;
        next_seq += 1;
        if let Some(period) = election_period(&fact.body) {
            if !facts.contains_key(period) {
                // Its period was withdrawn: the election has no effect (§8.3, §10).
                diagnostics.push(Diagnostic {
                    kind: DiagnosticKind::InvalidElection,
                    severity: Severity::Error,
                    at: fact.id.clone(),
                    scope: None,
                    qty: None,
                });
                continue;
            }
            match &fact.body {
                Body::MethodElection {
                    account,
                    asset,
                    method,
                    ..
                } => {
                    let target = plan::Target {
                        account: account.clone(),
                        asset: asset.clone(),
                    };
                    graph.append(plan::elect(&mut state, &fact.id, target, *method, full));
                }
                Body::ReportingCurrency { currency: to, .. } => {
                    let rate = prices.price(&fact.id, &state.reporting_currency, to);
                    let switched = currency::switch(&mut state, &fact.id, to, rate, arriving, full);
                    graph.append(switched.graph);
                    realizations.extend(switched.realizations);
                    diagnostics.extend(switched.diagnostics);
                }
                // Read before the fold, into `filing`: it changes no number.
                _ => {}
            }
            continue;
        }
        let currency = state.reporting_currency.clone();
        let moved = balance::moved(&state, &ctx, fact);
        let mut plan = planner::plan(&state, &ctx, fact);
        let raised = std::mem::take(&mut plan.diagnostics);
        match plan::apply(&mut state, &fact.id, seq, plan, full.then_some(&record)) {
            Ok(done) => {
                graph.append(done.graph);
                realizations.extend(done.realizations);
                expenses.extend(done.expenses);
                income.extend(done.income.map(|i| (fact.id.clone(), currency, i)));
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
        balance::apply(&mut state, moved);
    }
    // The periods this book files (§10.2): every filing election for its regime folded by now,
    // including those before a checkpoint's cut, which a resume always receives.
    let filing = ordered
        .iter()
        .filter(|(fact, at)| {
            !held.contains_key(&fact.id) && request.as_of.as_ref().is_none_or(|a| *at <= a)
        })
        .filter_map(|(fact, _)| match &fact.body {
            Body::FilingElection { regime, period }
                if regime == &request.book.regime && facts.contains_key(period) =>
            {
                Some(period.clone())
            }
            _ => None,
        })
        .collect();
    // Each asset's first use by the cut, for closes to judge a later `asset_info` by (§13). The
    // review's times, not the fold's: a resume judges by the same ones.
    let mut used: BTreeMap<AssetId, Timestamp> = request
        .checkpoint
        .iter()
        .flat_map(|c| &c.assets)
        .map(|a| (a.asset.clone(), a.first_use.clone()))
        .collect();
    if let Some(cut) = &cut {
        for (asset, at) in review.uses.iter().filter(|(_, at)| at <= cut) {
            let first = used.entry((*asset).clone()).or_insert_with(|| at.clone());
            if at < first {
                *first = at.clone();
            }
        }
    }
    let mut checkpoint =
        checkpoint::snapshot(&state, &request.book, cut, next_seq, &used, &aliases);
    checkpoint.known_as_of = request.known_as_of.clone();
    let folded = output::Folded {
        realizations,
        income,
        expenses,
        reconciliation,
        diagnostics,
        filing,
        graph: full.then_some(graph),
    };
    Ok(output::result(&state, folded, checkpoint, aliases))
}

/// The period an election takes effect from: a method's or a reporting currency's, or the one a
/// filing election files.
fn election_period(body: &Body) -> Option<&FactId> {
    match body {
        Body::MethodElection { from_period, .. } | Body::ReportingCurrency { from_period, .. } => {
            Some(from_period)
        }
        Body::FilingElection { period, .. } => Some(period),
        _ => None,
    }
}

/// What validation leaves for the fold.
struct Valid<'a> {
    /// The facts that count and aren't held, without retractions and dismissals.
    facts: BTreeMap<&'a FactId, &'a Fact>,
    /// The facts a close holds (§13): in the fold only to raise `held_for_review`.
    held: BTreeMap<&'a FactId, &'a Fact>,
    review: close::Review<'a>,
    /// Each asset's scale, from the counting `asset_info` facts not held (§5). Aliased assets have
    /// none: they're read as their targets.
    scales: BTreeMap<AssetId, u32>,
    /// Each aliased asset and the asset it's read as (§5), from the counting aliases not held.
    aliases: BTreeMap<AssetId, AssetId>,
    /// The book's reporting currency, read through the aliases.
    currency: AssetId,
}

/// Checks what the fold relies on: a known regime, unique fact IDs, retractions that resolve, and
/// for every fact that counts: every asset known, every quantity representable in its asset's
/// scale (§5), carry-over exchanges that change asset, elections (of a method, a reporting
/// currency, a filing book) and closes naming fiscal periods, one of each per target and time,
/// and, once a period is closed, every fact's `recorded_at`.
/// Returns the facts that count, without the retractions: a withdrawn fact is never read again.
/// A fact naming an aliased asset is returned as read through the aliases, kept in `rewritten`.
fn validate<'a>(
    request: &'a ComputeRequest,
    rewritten: &'a mut Vec<Fact>,
) -> Result<Valid<'a>, Vec<InputError>> {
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
    if let Some(c) = &request.checkpoint {
        if c.engine != ENGINE_VERSION {
            error(None, format!("the checkpoint is from engine {}", c.engine));
        }
        if c.book != request.book {
            error(None, "the checkpoint is from another book".into());
        }
        if let (Some(cut), Some(as_of)) = (&c.cut, &request.as_of)
            && as_of < cut
        {
            error(None, "as_of is before the checkpoint's cut".into());
        }
        // It holds only what was known by its own `known_as_of`: under another, facts before its
        // cut would count differently.
        if c.known_as_of != request.known_as_of {
            error(None, "the checkpoint is from another known_as_of".into());
        }
    }
    // As known then (§13): a fact recorded later is left out, exactly as if it weren't sent, so
    // its retraction, close or alias recorded later doesn't count either.
    let mut input: Vec<&'a Fact> = Vec::new();
    for fact in &request.facts {
        match (&request.known_as_of, request.recorded_at.get(&fact.id)) {
            (None, _) => input.push(fact),
            (Some(_), None) => error(
                Some(&fact.id),
                "no recorded_at, and known_as_of is given".into(),
            ),
            (Some(known), Some(at)) => {
                if at <= known {
                    input.push(fact);
                }
            }
        }
    }
    let mut all = BTreeMap::new();
    for &fact in &input {
        if all.insert(&fact.id, fact).is_some() {
            error(Some(&fact.id), "duplicate fact ID".into());
        }
    }
    // Retractions first: a withdrawn fact's content is never checked, so withdrawing it is how a
    // fact the engine refuses is corrected (§3.4). Closes, periods and dismissals are never held,
    // so their standing is known before the review; a retraction a close holds doesn't count.
    let first = retract::resolve(&all);
    let counted = |id: &FactId| !first.withdrawn.contains(id) && !first.cyclic.contains(id);
    let closing = all.values().any(|f| {
        counted(&f.id)
            && matches!(&f.body, Body::PeriodClose { period } if all.contains_key(period) && counted(period))
    });
    if closing && request.known_as_of.is_none() {
        for fact in &input {
            if !request.recorded_at.contains_key(&fact.id) {
                error(
                    Some(&fact.id),
                    "no recorded_at, and a period is closed".into(),
                );
            }
        }
    }
    let prior: BTreeMap<AssetId, Timestamp> = request
        .checkpoint
        .iter()
        .flat_map(|c| &c.assets)
        .map(|a| (a.asset.clone(), a.first_use.clone()))
        .collect();
    let class = alias::components(all.values().copied().filter(|f| counted(&f.id)));
    let review = close::review(
        &all,
        counted,
        &request.recorded_at,
        &request.book.reporting_currency,
        &prior,
        &class,
    );
    let late = |id: &FactId| matches!(review.of(id), close::Status::Held | close::Status::LeftOut);
    let retractions = if all
        .values()
        .any(|f| matches!(f.body, Body::Retract { .. }) && late(&f.id))
    {
        let on_time = all
            .iter()
            .filter(|(id, f)| !(matches!(f.body, Body::Retract { .. }) && late(id)))
            .map(|(id, f)| (*id, *f))
            .collect();
        retract::resolve(&on_time)
    } else {
        first
    };
    for id in &retractions.cyclic {
        error(
            Some(id),
            "the retraction's standing depends on itself through a cycle".into(),
        );
    }
    let counts =
        |id: &FactId| !retractions.withdrawn.contains(id) && !retractions.cyclic.contains(id);
    // The aliases in force, for the whole history (§5); a held one is computed as if absent.
    let (aliases, refused) = alias::resolve(
        all.values()
            .copied()
            .filter(|f| counts(&f.id) && !late(&f.id)),
    );
    for (id, why) in refused {
        error(Some(id), why);
    }
    let read = |asset: &AssetId| aliases.get(asset).unwrap_or(asset).clone();
    let currency = read(&request.book.reporting_currency);
    // Every fact as the engine reads it, in input order: an aliased asset named is its target.
    let at: Vec<Option<Fact>> = input.iter().map(|f| alias::rewrite(f, &aliases)).collect();
    let named: Vec<bool> = at.iter().map(Option::is_some).collect();
    rewritten.extend(at.into_iter().flatten());
    let rewritten: &'a Vec<Fact> = rewritten;
    let mut next = rewritten.iter();
    let read_facts: Vec<(&'a Fact, bool)> = input
        .iter()
        .copied()
        .zip(named)
        .map(|(f, n)| (if n { next.next().expect("one each") } else { f }, n))
        .collect();
    let all: BTreeMap<&'a FactId, &'a Fact> = read_facts.iter().map(|(f, _)| (&f.id, *f)).collect();
    // One info per asset and per account, for the whole history (§5, §6). A held one is computed
    // as if absent: the one it would replace still counts, since its retraction is held too. An
    // aliased asset's info is never read: it's read as its target.
    let mut scales = BTreeMap::new();
    let mut accounts = BTreeSet::new();
    for fact in all.values().filter(|f| counts(&f.id) && !late(&f.id)) {
        match &fact.body {
            Body::AssetInfo { asset, .. } if aliases.contains_key(asset) => {}
            Body::AssetInfo { asset, scale, .. }
                if scales.insert(asset.clone(), *scale).is_some() =>
            {
                error(Some(&fact.id), format!("{asset} has two asset infos"));
            }
            Body::AccountInfo { account, .. } if !accounts.insert(account) => {
                error(Some(&fact.id), format!("{account} has two account infos"));
            }
            _ => {}
        }
    }
    if !scales.contains_key(&currency) {
        error(None, "the reporting currency has no asset info".into());
    }
    if let Some(c) = &request.checkpoint {
        for a in &c.assets {
            // A checkpoint is folded under its aliases: an asset read as another since can't
            // resume from it.
            if a.alias_of.as_ref().unwrap_or(&a.asset) != &read(&a.asset) {
                error(
                    None,
                    format!("the checkpoint holds {} under another alias", a.asset),
                );
            }
            match scales.get(&read(&a.asset)) {
                None => error(
                    None,
                    format!("the checkpoint holds unknown asset {}", a.asset),
                ),
                Some(&scale) if scale != a.scale => error(
                    None,
                    format!("the checkpoint holds {} at another scale", a.asset),
                ),
                Some(_) => {}
            }
        }
        for asset in checkpoint::assets(c) {
            if !scales.contains_key(asset) {
                error(None, format!("the checkpoint holds unknown asset {asset}"));
            }
        }
    }
    let mut closed = BTreeSet::new();
    for &(fact, aliased) in &read_facts {
        if !counts(&fact.id) {
            continue;
        }
        // A fact that names one asset twice only once aliases are applied says so.
        let once = if aliased {
            " once aliases are applied"
        } else {
            ""
        };
        let mut check = |asset: &AssetId, qty: Option<&Decimal>| match scales.get(asset) {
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
                        format!("a wrap or migration must change the asset{once}"),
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
            Body::ReportingCurrency { currency, .. } => check(currency, None),
            Body::BalanceSnapshot { asset, qty, .. } => check(asset, Some(qty)),
            Body::Rebase { asset, delta, .. } | Body::Adjustment { asset, delta, .. } => {
                check(asset, Some(&delta.qty));
            }
            Body::Reorganization {
                from,
                outputs,
                cash,
            } => {
                let issued: Vec<&Issued> = outputs.iter().chain(cash).collect();
                check(from, None);
                for o in &issued {
                    check(&o.asset, None);
                }
                // Each asset issued once, so every output's nodes have their own scope; cash in
                // the asset reorganized would be an output.
                let assets: BTreeSet<&AssetId> = issued.iter().map(|o| &o.asset).collect();
                if assets.len() != issued.len() {
                    error(
                        Some(&fact.id),
                        format!("a reorganization issues each asset once{once}"),
                    );
                }
                if cash.as_ref().is_some_and(|c| &c.asset == from) {
                    error(
                        Some(&fact.id),
                        format!("cash must be another asset than the one reorganized{once}"),
                    );
                }
                // The basis is divided exactly, or not at all (§9.7).
                let given: Vec<_> = issued
                    .iter()
                    .filter_map(|o| o.basis_fraction.as_ref())
                    .collect();
                if given.len() == issued.len() {
                    let sum: BigRational = given.iter().map(|f| number::decimal_value(f)).sum();
                    if sum != BigRational::from_integer(1.into()) {
                        error(
                            Some(&fact.id),
                            "basis fractions must sum to exactly 1".into(),
                        );
                    }
                } else if !given.is_empty() {
                    error(
                        Some(&fact.id),
                        "basis fractions are given for every output and the cash, or for none"
                            .into(),
                    );
                }
            }
            Body::FilingElection { .. } | Body::AssetInfo { .. } | Body::AccountInfo { .. } => {}
            // The asset aliased needs no scale; its target does.
            Body::AssetAlias { alias_of, .. } => check(&read(alias_of), None),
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
                    error(
                        Some(&fact.id),
                        format!("a price must quote another asset{once}"),
                    );
                }
            }
            Body::Retract { fact: target, .. } | Body::Dismiss { fact: target, .. } => {
                if !all.contains_key(target) {
                    error(Some(&fact.id), format!("{target} isn't a fact"));
                }
            }
            // A close freezes the books up to a fiscal period's end (§13).
            Body::PeriodClose { period } => {
                if all.contains_key(period) && !counts(period) {
                    continue; // its period was withdrawn: inert, a diagnostic in the fold
                }
                match all.get(period).map(|f| &f.body) {
                    Some(Body::PeriodDefinition {
                        kind: PeriodKind::Fiscal,
                        ..
                    }) => {
                        if !closed.insert(period) {
                            error(Some(&fact.id), "the period is closed twice".into());
                        }
                    }
                    Some(Body::PeriodDefinition { .. }) => {
                        error(Some(&fact.id), "a close must name a fiscal period".into());
                    }
                    _ => error(Some(&fact.id), format!("{period} isn't a period")),
                }
            }
        }
    }
    // An election takes effect at a fiscal period's start; two for one target at one instant
    // would leave the method (or currency) nobody's choice (§8.3, §10.1). A period has one
    // filing book (§10.2).
    let mut elected = BTreeSet::new();
    let mut switched = BTreeSet::new();
    let mut filed = BTreeSet::new();
    for fact in all.values().filter(|f| counts(&f.id)) {
        let Some(from_period) = election_period(&fact.body) else {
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
                let clash = match &fact.body {
                    Body::MethodElection { account, asset, .. } => (!elected
                        .insert((account, asset, start)))
                    .then_some("two elections for one target take effect at one time"),
                    Body::ReportingCurrency { .. } => (!switched.insert(start))
                        .then_some("two reporting currencies take effect at one time"),
                    _ => {
                        (!filed.insert(from_period)).then_some("a period has two filing elections")
                    }
                };
                if let Some(why) = clash {
                    error(Some(&fact.id), why.into());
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
    if !errors.is_empty() {
        return Err(errors);
    }
    let mut facts = BTreeMap::new();
    let mut held = BTreeMap::new();
    for (id, f) in all {
        if !counts(id) {
            continue;
        }
        match review.of(id) {
            close::Status::Held => {
                held.insert(id, f);
            }
            close::Status::LeftOut => {}
            // Read here, not folded: an info holds for the whole history.
            _ if matches!(
                f.body,
                Body::Retract { .. }
                    | Body::Dismiss { .. }
                    | Body::AssetInfo { .. }
                    | Body::AssetAlias { .. }
                    | Body::AccountInfo { .. }
            ) => {}
            _ => {
                facts.insert(id, f);
            }
        }
    }
    Ok(Valid {
        facts,
        held,
        review,
        scales,
        aliases,
        currency,
    })
}
