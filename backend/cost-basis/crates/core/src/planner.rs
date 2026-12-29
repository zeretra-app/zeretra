//! The neutral planners (spec §9, §10) and the matchers (§8). Each reads the state and returns a
//! plan; nothing here changes the state.
//!
//! Neutral rules this slice settles (each in the spec's decisions log):
//! - A fee is spent like any holding and doesn't realize. Its cost goes into the basis of what the
//!   fill acquires; when nothing non-reporting is acquired, it reduces the proceeds instead; when
//!   neither exists, it's an expense. A fee in the get asset is taken from what arrives. A `Fee`
//!   naming an exchange or a transfer out is paid exactly like its own fee (§9.4).
//! - A wrap or migration into the reporting currency is a trade: a reporting-currency node's cost
//!   is always its quantity, so basis can't be carried into it.
//! - A linked transfer that arrives with less than left carries all the basis (the difference was
//!   a fee), split across the arriving quantity; in the reporting currency the difference is an
//!   expense. One that arrives with more brings the excess as an intake of unknown basis.
//! - An `Expense` is a fee on its own, of its kind. A `Slash` is a disposal at proceeds 0, except
//!   in the reporting currency, where it's an expense (§9.5).

use crate::declaration::Declarations;
use crate::fact::{
    AccountId, Amount, AssetId, Body, Delta, Exchange, ExchangeKind, ExpenseKind, Fact, FactId,
    Issued, Timestamp, Transfer,
};
use crate::fee::Fees;
use crate::model::{Diagnostic, DiagnosticKind, Method, NodeId, Origin, Scope, Severity};
use crate::number::{apportion, decimal_value, pow10, to_units, units_value};
use crate::order::Links;
use crate::plan::{
    Create, ExpenseEntry, Holdings, IncomeEntry, Lot, Plan, Realize, Route, Slice, Source, Spend,
    State, Transit, TransitOut,
};
use crate::price::{Priced, Prices};
use crate::selection::Selections;
use num_bigint::BigInt;
use num_rational::BigRational;
use num_traits::{Signed, Zero};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

pub(crate) struct Ctx<'a> {
    pub facts: &'a BTreeMap<&'a FactId, &'a Fact>,
    pub links: &'a Links,
    pub selections: &'a Selections,
    pub periods: &'a crate::period::Periods,
    pub declarations: &'a Declarations,
    pub prices: &'a Prices,
    pub fees: &'a Fees,
}

/// One consumed part of a pick, in the order the matcher chose.
struct Part {
    source: Source,
    qty: BigInt,
    origin: Origin,
    acquired_at: crate::fact::Timestamp,
}

pub(crate) fn plan(state: &State, ctx: &Ctx<'_>, fact: &Fact) -> Plan {
    let mut plan = Plan::default();
    match &fact.body {
        Body::Exchange(x) => exchange(state, ctx, fact, x, &mut plan),
        Body::TransferOut(t) => transfer_out(state, ctx, fact, t, &mut plan),
        Body::TransferIn(t) => transfer_in(state, ctx, fact, t, &mut plan),
        Body::TransferLink { .. } => {
            if let Some(problem) = ctx.links.problems.get(&fact.id) {
                plan.diagnostics.push(problem.clone());
            }
        }
        Body::LotSelect { .. } => {
            if let Some(problem) = ctx.selections.problems.get(&fact.id) {
                plan.diagnostics.push(problem.clone());
            }
        }
        Body::PriceObservation { .. } => {
            if let Some(problem) = ctx.prices.problems.get(&fact.id) {
                plan.diagnostics.push(problem.clone());
            }
        }
        Body::PeriodDefinition { .. } => {
            if let Some(problem) = ctx.periods.problems.get(&fact.id) {
                plan.diagnostics.push(problem.clone());
            }
        }
        Body::OpeningBalance {
            account,
            asset,
            qty,
            basis,
            acquired_at,
        } => {
            let scope = Scope {
                account: account.clone(),
                asset: asset.clone(),
            };
            if !state.blocked.contains(&scope) {
                let qty = units(state, asset, qty);
                let (fresh, declared_at) =
                    intake_basis(state, ctx, fact, &scope, &qty, basis.as_ref(), &mut plan);
                let acquired_at = acquired_at
                    .clone()
                    .or(declared_at)
                    .unwrap_or_else(|| fact.occurred_at.clone());
                plan.creates.push(Create {
                    scope,
                    id: NodeId {
                        origin: Origin::Fact(fact.id.clone()),
                        event: None,
                    },
                    qty,
                    acquired_at,
                    fresh,
                });
            }
        }
        Body::BasisDeclaration { .. } => {
            if let Some(problem) = ctx.declarations.problems.get(&fact.id) {
                plan.diagnostics.push(problem.clone());
            }
        }
        Body::Fee {
            account,
            asset,
            qty,
            ..
        } => {
            // A fee joined to an event was paid with it (§9.4).
            if !ctx.fees.joined.contains(&fact.id) {
                if let Some(problem) = ctx.fees.problems.get(&fact.id) {
                    plan.diagnostics.push(problem.clone());
                }
                let scope = Scope {
                    account: account.clone(),
                    asset: asset.clone(),
                };
                let fees = BTreeMap::from([(scope, units(state, asset, qty))]);
                pay(state, ctx, fact, fees, &FeeTo::Expense, &mut plan);
            }
        }
        Body::Expense {
            account,
            asset,
            qty,
            kind,
        } => {
            let scope = Scope {
                account: account.clone(),
                asset: asset.clone(),
            };
            let paid = BTreeMap::from([(scope, units(state, asset, qty))]);
            pay(state, ctx, fact, paid, &FeeTo::Expense, &mut plan);
            for e in &mut plan.expenses {
                e.kind = *kind;
            }
        }
        Body::Slash {
            account,
            asset,
            qty,
        } => {
            let scope = Scope {
                account: account.clone(),
                asset: asset.clone(),
            };
            let lost = units(state, asset, qty);
            if state.is_reporting(&scope) {
                // The reporting currency's gain is always 0 (§6): its loss is an expense.
                pay(
                    state,
                    ctx,
                    fact,
                    BTreeMap::from([(scope, lost)]),
                    &FeeTo::Expense,
                    &mut plan,
                );
                for e in &mut plan.expenses {
                    e.kind = ExpenseKind::Slash;
                }
            } else if let Some(parts) = pick(state, ctx, &scope, &lost, fact, &mut plan) {
                // A disposal for nothing: the lost lots' basis is a realized loss.
                plan.realize.push(Realize {
                    scope: scope.clone(),
                    qty: lost.clone(),
                    proceeds: Some(BigRational::zero()),
                    override_valued: false,
                    basis_unknown: false,
                });
                let segments = vec![(lost, Route::Disposal(0))];
                plan.spends.extend(route_parts(&scope, &parts, segments));
            }
        }
        Body::Income {
            account,
            asset,
            qty,
            kind,
            accrued_at,
            valuation,
        } => income(
            state,
            ctx,
            fact,
            (account, asset, qty),
            *kind,
            accrued_at,
            valuation,
            &mut plan,
        ),
        Body::Rebase {
            account,
            asset,
            delta,
            ..
        } => rebase(state, ctx, fact, account, asset, delta, &mut plan),
        // An unexplained difference is a transfer nothing explains (§9.8): more is an intake of
        // unknown basis (declarable), less leaves tracking.
        Body::Adjustment {
            account,
            asset,
            delta,
            ..
        } => {
            let t = Transfer {
                account: account.clone(),
                asset: asset.clone(),
                qty: delta.qty.clone(),
            };
            if delta.increase {
                transfer_in(state, ctx, fact, &t, &mut plan);
            } else {
                transfer_out(state, ctx, fact, &t, &mut plan);
            }
        }
        Body::Reorganization {
            from,
            outputs,
            cash,
        } => reorganization(state, ctx, fact, from, outputs, cash.as_ref(), &mut plan),
        Body::MethodElection { .. }
        | Body::ReportingCurrency { .. }
        | Body::FilingElection { .. } => unreachable!("the core folds elections itself"),
        Body::Retract { .. } => unreachable!("retractions are resolved before the fold"),
        Body::PeriodClose { .. } => unreachable!("the core folds closes itself"),
        Body::Dismiss { .. } => unreachable!("dismissals are resolved before the fold"),
        Body::BalanceSnapshot { .. } => unreachable!("the core compares snapshots itself"),
        Body::AssetInfo { .. } | Body::AssetAlias { .. } | Body::AccountInfo { .. } => {
            unreachable!("infos are read before the fold")
        }
    }
    plan
}

fn units(state: &State, asset: &AssetId, qty: &crate::fact::Decimal) -> BigInt {
    to_units(qty, state.scale(asset)).expect("quantities are validated before the fold")
}

fn amount_units(state: &State, amount: &Amount) -> BigInt {
    units(state, &amount.asset, &amount.qty)
}

fn diagnostic(kind: DiagnosticKind, severity: Severity, fact: &Fact, scope: &Scope) -> Diagnostic {
    Diagnostic {
        kind,
        severity,
        at: fact.id.clone(),
        scope: Some(scope.clone()),
        qty: None,
    }
}

/// The cost of an intake the event itself may not price: `qty` of `scope` arriving with `own`
/// basis, or the intake's declaration (§9). The reporting currency's cost is its quantity, and no
/// basis is read for it. A basis in another currency is converted by a price observed for the
/// intake (§9.2), and is unknown without one (`missing_price`). With no basis the cost is
/// unknown (`unknown_basis`). Also returns a declared acquisition date, which holds in every
/// book.
fn intake_basis(
    state: &State,
    ctx: &Ctx<'_>,
    fact: &Fact,
    scope: &Scope,
    qty: &BigInt,
    own: Option<&Amount>,
    plan: &mut Plan,
) -> (Option<BigRational>, Option<Timestamp>) {
    let declared = ctx.declarations.by_intake.get(&fact.id);
    let declared_at = declared.and_then(|d| d.acquired_at.clone());
    if state.is_reporting(scope) {
        return (Some(reporting_value(state, qty)), declared_at);
    }
    let cost = match own.or(declared.map(|d| &d.cost)) {
        Some(basis) if basis.asset == state.reporting_currency => {
            Some(reporting_value(state, &amount_units(state, basis)))
        }
        Some(basis) => match ctx
            .prices
            .price(&fact.id, &basis.asset, &state.reporting_currency)
        {
            Priced::Known { value, .. } => Some(decimal_value(&basis.qty) * value),
            unpriced => {
                missing_price(unpriced, fact, scope, Some(qty), plan);
                None
            }
        },
        None => {
            let mut d = diagnostic(DiagnosticKind::UnknownBasis, Severity::Error, fact, scope);
            d.qty = Some(qty.clone());
            plan.diagnostics.push(d);
            None
        }
    };
    (cost, declared_at)
}

/// Raises what an unpriced value needs: the conflict, if observations disagree, and
/// `missing_price` at the event.
fn missing_price(
    unpriced: Priced,
    fact: &Fact,
    scope: &Scope,
    qty: Option<&BigInt>,
    plan: &mut Plan,
) {
    if let Priced::Conflicting(ids) = unpriced {
        plan.diagnostics
            .extend(ids.into_iter().map(|id| Diagnostic {
                kind: DiagnosticKind::ConflictingPrices,
                severity: Severity::Error,
                at: id,
                scope: None,
                qty: None,
            }));
    }
    let mut d = diagnostic(DiagnosticKind::MissingPrice, Severity::Error, fact, scope);
    d.qty = qty.cloned();
    plan.diagnostics.push(d);
}

/// The value of `qty` base units of the reporting currency.
fn reporting_value(state: &State, qty: &BigInt) -> BigRational {
    units_value(qty, state.scale(&state.reporting_currency))
}

/// What spending `qty` from `scope` consumes, by the book's method, or `None` if the scope is
/// blocked. Quantity beyond what's open becomes a shortfall part, with a diagnostic.
fn pick<'s>(
    state: &'s State,
    ctx: &Ctx<'_>,
    scope: &Scope,
    qty: &BigInt,
    fact: &Fact,
    plan: &mut Plan,
) -> Option<Vec<Part>> {
    if state.blocked.contains(scope) || plan.block.contains(scope) {
        return None;
    }
    let mut parts = Vec::new();
    let mut left = qty.clone();
    match state.holdings.get(scope) {
        Some(Holdings::Lots(lots)) => {
            // The lots a spend takes, in its method's order: only as many as it needs.
            let enough = |order: &mut dyn Iterator<Item = &'s Lot>| {
                let mut need = qty.clone();
                let mut taken: Vec<(&Lot, BigInt)> = Vec::new();
                for lot in order {
                    if !need.is_positive() {
                        break;
                    }
                    need -= &lot.qty;
                    taken.push((lot, lot.qty.clone()));
                }
                taken
            };
            let order: Vec<(&Lot, BigInt)> = match state.method_of(scope) {
                Method::Fifo => enough(&mut lots.fifo()),
                Method::Lifo => enough(&mut lots.fifo().rev()),
                Method::Hifo => {
                    if qty < lots.qty() && lots.any_unknown() {
                        // Which nodes HIFO takes depends on a cost nobody knows (§11).
                        plan.block.push(scope.clone());
                        plan.diagnostics.push(diagnostic(
                            DiagnosticKind::HifoUnknownBasis,
                            Severity::Error,
                            fact,
                            scope,
                        ));
                        return None;
                    }
                    enough(&mut lots.hifo())
                }
                Method::SpecId => {
                    let all = lots.fifo().map(|l| (l, l.qty.clone())).collect();
                    spec_id(state, ctx, scope, qty, fact, plan, all)?
                }
                Method::Avg => unreachable!("AVG scopes hold a pool"),
            };
            for (lot, limit) in order {
                if left.is_zero() {
                    break;
                }
                let take = (&left).min(&limit).clone();
                left -= &take;
                parts.push(Part {
                    source: Source::Node(lot.id.clone()),
                    qty: take,
                    origin: lot.id.origin.clone(),
                    acquired_at: lot.acquired_at.clone(),
                });
            }
        }
        Some(Holdings::Pool(pool)) => {
            // Cost is the average; which origins leave is FIFO tracking (§8.1).
            for part in pool.parts.iter() {
                if left.is_zero() {
                    break;
                }
                let take = (&left).min(&part.qty).clone();
                left -= &take;
                parts.push(Part {
                    source: Source::Pool(part.origin.clone()),
                    qty: take,
                    origin: part.origin.clone(),
                    acquired_at: part.acquired_at.clone(),
                });
            }
        }
        _ => {}
    }
    if left.is_positive() {
        let severity = if state.is_reporting(scope) {
            Severity::Warning
        } else {
            Severity::Error
        };
        let mut d = diagnostic(DiagnosticKind::Shortfall, severity, fact, scope);
        d.qty = Some(left.clone());
        plan.diagnostics.push(d);
        parts.push(Part {
            source: Source::Shortfall,
            qty: left,
            origin: Origin::Shortfall(fact.id.clone()),
            acquired_at: fact.occurred_at.clone(),
        });
    }
    Some(parts)
}

/// Spec ID's choice in a lot-based scope (§8.2): the lots to take from, oldest first, each with
/// the most to take from it; or `None` when the scope blocks.
///
/// A choice is needed unless the spend takes everything open, or every open node has one origin.
/// Without a needed choice the spend is pending; the reporting currency never is, and falls back
/// to FIFO, because its choice can't change any value (basis is quantity, gain is 0).
#[allow(clippy::too_many_arguments)]
fn spec_id<'l>(
    state: &State,
    ctx: &Ctx<'_>,
    scope: &Scope,
    qty: &BigInt,
    fact: &Fact,
    plan: &mut Plan,
    order: Vec<(&'l Lot, BigInt)>,
) -> Option<Vec<(&'l Lot, BigInt)>> {
    // `order` comes in FIFO's order.
    let open: BigInt = order.iter().map(|(l, _)| &l.qty).sum();
    let taken = qty.min(&open).clone();
    let origins: BTreeSet<&Origin> = order.iter().map(|(l, _)| &l.id.origin).collect();
    let needs_choice = taken < open && origins.len() > 1;
    let reporting = state.is_reporting(scope);
    let mut block = |kind| {
        plan.block.push(scope.clone());
        plan.diagnostics
            .push(diagnostic(kind, Severity::Error, fact, scope));
        None
    };
    let chosen = match ctx.selections.get(&fact.id, &scope.asset) {
        None if needs_choice && !reporting => return block(DiagnosticKind::PendingSelection),
        None => return Some(order),
        Some(None) if needs_choice && !reporting => {
            return block(DiagnosticKind::InvalidSelection);
        }
        Some(None) => return Some(order),
        Some(Some(chosen)) => chosen,
    };
    // Each named origin must have that much open here, and together they must be what's taken
    // from open nodes (a shortfall can't be selected).
    let open_of = |origin: &FactId| -> BigInt {
        order
            .iter()
            .filter(|(l, _)| l.id.origin == Origin::Fact(origin.clone()))
            .map(|(l, _)| &l.qty)
            .sum()
    };
    let total: BigInt = chosen.values().sum();
    let valid = total == taken && chosen.iter().all(|(o, q)| q <= &open_of(o));
    if !valid {
        if reporting {
            plan.diagnostics.push(diagnostic(
                DiagnosticKind::InvalidSelection,
                Severity::Warning,
                fact,
                scope,
            ));
            return Some(order);
        }
        return block(DiagnosticKind::InvalidSelection);
    }
    let mut left: BTreeMap<&FactId, BigInt> = chosen.iter().map(|(o, q)| (o, q.clone())).collect();
    let mut picked = Vec::new();
    for (lot, _) in order {
        let Origin::Fact(origin) = &lot.id.origin else {
            continue;
        };
        if let Some(rest) = left.get_mut(origin).filter(|r| r.is_positive()) {
            let take = (&*rest).min(&lot.qty).clone();
            *rest -= &take;
            picked.push((lot, take));
        }
    }
    Some(picked)
}

/// Lays `segments` (quantities with their routes, in order) over the picked parts: one spend per
/// part, sliced where a segment ends. The segments must add up to the parts.
fn route_parts(scope: &Scope, parts: &[Part], segments: Vec<(BigInt, Route)>) -> Vec<Spend> {
    let mut spends: Vec<Spend> = parts
        .iter()
        .map(|p| Spend {
            scope: scope.clone(),
            from: p.source.clone(),
            slices: Vec::new(),
        })
        .collect();
    let mut segments = segments.into_iter().filter(|(q, _)| q.is_positive());
    let mut current = segments.next();
    for (part, spend) in parts.iter().zip(&mut spends) {
        let mut left = part.qty.clone();
        while left.is_positive() {
            let (seg_left, to) = current.as_mut().expect("segments cover the parts");
            let take = (&left).min(&*seg_left).clone();
            spend.slices.push(Slice {
                qty: take.clone(),
                to: to.clone(),
            });
            left -= &take;
            *seg_left -= &take;
            if seg_left.is_zero() {
                current = segments.next();
            }
        }
    }
    assert!(current.is_none(), "segments exceed the parts");
    spends
}

/// Groups the `Pending` slices by origin (a pool's too: it tracks them), allocates `target` arriving units
/// across the groups in proportion (or keeps the consumed quantities when `target` is `None`),
/// and routes each group's slices with `to(group index)`. A group allocated nothing gives its
/// cost to the group allocated the most. Returns the groups: origin, acquired_at, quantity.
fn carry(
    parts: &[Part],
    spends: &mut [Spend],
    target: Option<&BigInt>,
    to: impl Fn(usize) -> Route,
) -> Vec<(Origin, crate::fact::Timestamp, BigInt)> {
    let mut groups: BTreeMap<Origin, (crate::fact::Timestamp, BigInt)> = BTreeMap::new();
    let key = |part: &Part| (part.origin.clone(), part.acquired_at.clone());
    for (part, spend) in parts.iter().zip(spends.iter()) {
        let pending: BigInt = spend
            .slices
            .iter()
            .filter(|s| s.to == Route::Pending)
            .map(|s| &s.qty)
            .sum();
        if pending.is_positive() {
            let (origin, at) = key(part);
            let entry = groups
                .entry(origin)
                .or_insert_with(|| (at.clone(), BigInt::zero()));
            entry.0 = entry.0.clone().min(at);
            entry.1 += pending;
        }
    }
    let weights: Vec<BigInt> = groups.values().map(|(_, q)| q.clone()).collect();
    let alloc = match target {
        Some(t) if !weights.is_empty() => apportion(t, &weights),
        _ => weights,
    };
    let mut out = Vec::new();
    let mut index: BTreeMap<&Origin, usize> = BTreeMap::new();
    for ((origin, (at, _)), qty) in groups.iter().zip(&alloc) {
        if qty.is_positive() {
            index.insert(origin, out.len());
            out.push((origin.clone(), at.clone(), qty.clone()));
        }
    }
    let largest = (0..out.len()).min_by_key(|&i| (Reverse(&out[i].2), i));
    for (part, spend) in parts.iter().zip(spends.iter_mut()) {
        let (origin, _) = key(part);
        for slice in spend.slices.iter_mut().filter(|s| s.to == Route::Pending) {
            slice.to = match index.get(&origin).copied().or(largest) {
                Some(i) => to(i),
                None => Route::External,
            };
        }
    }
    out
}

/// Where the fees an event pays go (§9, §9.4).
#[derive(Clone)]
enum FeeTo {
    /// Into created nodes, by weight.
    Into(Vec<(usize, BigInt)>),
    /// Off the proceeds of realization `i`.
    Deduct(usize),
    /// Into the plan's transit groups, by weight.
    Transit(Vec<(usize, BigInt)>),
    /// An expense: nothing the event creates can carry it.
    Expense,
    /// Into a blocked scope: out of tracking.
    External,
}

impl FeeTo {
    /// The route for `qty` of a fee paid from `scope`; an expense gets its entry, one per scope.
    fn route(&self, plan: &mut Plan, scope: &Scope, qty: &BigInt) -> Route {
        match self {
            Self::Into(w) => Route::Into(w.clone()),
            Self::Deduct(r) => Route::Deduct(*r),
            Self::Transit(w) => Route::Transit(w.clone()),
            Self::External => Route::External,
            Self::Expense => Route::Expense(expense(plan, scope, qty)),
        }
    }

    /// What a fee that couldn't be spent (its scope is blocked) leaves unknown. Returns whether
    /// it's the transit's cost.
    fn unpaid(&self, plan: &mut Plan, scope: &Scope, qty: &BigInt) -> bool {
        match self {
            Self::Into(w) => {
                for (n, _) in w {
                    plan.creates[*n].fresh = None;
                }
            }
            Self::Deduct(r) => plan.realize[*r].proceeds = None,
            Self::Transit(_) => return true,
            Self::Expense => {
                let e = expense(plan, scope, qty);
                plan.expenses[e].unknown = true;
            }
            Self::External => {}
        }
        false
    }
}

/// The plan's expense entry for `scope`, made or grown by `qty`.
fn expense(plan: &mut Plan, scope: &Scope, qty: &BigInt) -> usize {
    if let Some(e) = plan.expenses.iter().position(|e| &e.scope == scope) {
        plan.expenses[e].qty += qty;
        return e;
    }
    plan.expenses.push(ExpenseEntry {
        scope: scope.clone(),
        qty: qty.clone(),
        kind: ExpenseKind::Fee,
        taken: BigInt::zero(),
        fresh: Some(BigRational::zero()),
        unknown: false,
    });
    plan.expenses.len() - 1
}

/// Every fee `fact` pays: its own (`own`) and every `Fee` joined to it (§9.4), summed per scope.
fn fees_of(
    state: &State,
    ctx: &Ctx<'_>,
    fact: &Fact,
    own: Option<(Scope, BigInt)>,
) -> BTreeMap<Scope, BigInt> {
    let mut fees: BTreeMap<Scope, BigInt> = BTreeMap::new();
    let joined = ctx.fees.by_event.get(&fact.id).into_iter().flatten();
    let joined = joined.map(|(scope, qty)| (scope.clone(), units(state, &scope.asset, qty)));
    for (scope, qty) in own.into_iter().chain(joined) {
        *fees.entry(scope).or_default() += qty;
    }
    fees
}

/// Spends each fee in `fees` and routes it by `to`. Returns whether an unpaid fee left the
/// transit's cost unknown.
fn pay(
    state: &State,
    ctx: &Ctx<'_>,
    fact: &Fact,
    fees: BTreeMap<Scope, BigInt>,
    to: &FeeTo,
    plan: &mut Plan,
) -> bool {
    let mut transit_unknown = false;
    for (scope, qty) in fees {
        match pick(state, ctx, &scope, &qty, fact, plan) {
            Some(parts) => {
                let route = to.route(plan, &scope, &qty);
                plan.spends
                    .extend(route_parts(&scope, &parts, vec![(qty, route)]));
            }
            None => transit_unknown |= to.unpaid(plan, &scope, &qty),
        }
    }
    transit_unknown
}

/// Routes every slice after the first `skip` units of `spends` (in order) to `to`.
fn reroute_tail(spends: &mut [Spend], skip: &BigInt, to: &Route) {
    let mut seen = BigInt::zero();
    for slice in spends.iter_mut().flat_map(|s| &mut s.slices) {
        if &seen >= skip {
            slice.to = to.clone();
        }
        seen += &slice.qty;
    }
}

fn exchange(state: &State, ctx: &Ctx<'_>, fact: &Fact, x: &Exchange, plan: &mut Plan) {
    let rc = &state.reporting_currency;
    let scope = |asset: &AssetId| Scope {
        account: x.account.clone(),
        asset: asset.clone(),
    };
    let give = scope(&x.give.asset);
    let get = scope(&x.get.asset);
    let give_qty = amount_units(state, &x.give);
    let get_qty = amount_units(state, &x.get);
    let own = x
        .fee
        .as_ref()
        .map(|f| (scope(&f.asset), amount_units(state, f)));
    let mut fees = fees_of(state, ctx, fact, own);
    let give_fee = fees.remove(&give).unwrap_or_default();
    // A fee in the get asset is taken from what arrives; beyond that, it's spent from the scope.
    let get_fee = fees.remove(&get).unwrap_or_default();
    let mut get_net = &get_qty - &get_fee;
    if get_net.is_negative() {
        fees.insert(get.clone(), -std::mem::take(&mut get_net));
    }
    let get_blocked = state.blocked.contains(&get);

    if x.kind == ExchangeKind::Trade || &x.get.asset == rc {
        let mut override_valued = false;
        let value = if &x.give.asset == rc {
            Some(reporting_value(state, &give_qty))
        } else if &x.get.asset == rc {
            Some(reporting_value(state, &get_qty))
        } else {
            match ctx.prices.exchange(&fact.id, x, rc) {
                Priced::Known { value, by_user } => {
                    override_valued = by_user;
                    Some(value)
                }
                unpriced => {
                    missing_price(unpriced, fact, &give, None, plan);
                    None
                }
            }
        };
        let intake = (get_net.is_positive() && !get_blocked).then(|| {
            plan.creates.push(Create {
                scope: get.clone(),
                id: NodeId {
                    origin: Origin::Fact(fact.id.clone()),
                    event: None,
                },
                qty: get_net.clone(),
                acquired_at: fact.occurred_at.clone(),
                fresh: if &x.get.asset == rc {
                    Some(reporting_value(state, &get_net))
                } else {
                    value.clone()
                },
            });
            plan.creates.len() - 1
        });
        if get_fee.is_positive() && !get_net.is_positive() && &x.get.asset != rc && !get_blocked {
            // The fee took all that arrived: what the fill acquired was spent on it at once.
            let e = expense(plan, &get, &get_qty);
            let entry = &mut plan.expenses[e];
            entry.taken = get_qty.clone();
            entry.fresh = value.clone();
            entry.unknown = value.is_none();
        }
        // Capitalized into what the fill acquires, else off the proceeds, else an expense (§9).
        let fee_to = |r: Option<usize>| match (intake, r) {
            (Some(n), _) if &x.get.asset != rc => FeeTo::Into(vec![(n, BigInt::from(1))]),
            (_, Some(r)) if &x.give.asset != rc => FeeTo::Deduct(r),
            _ => FeeTo::Expense,
        };
        let mut realization = None;
        let mut give_unpaid = false;
        match pick(state, ctx, &give, &(&give_qty + &give_fee), fact, plan) {
            Some(parts) => {
                let r = plan.realize.len();
                plan.realize.push(Realize {
                    scope: give.clone(),
                    qty: give_qty.clone(),
                    proceeds: if &x.get.asset == rc {
                        Some(reporting_value(state, &get_net))
                    } else {
                        value.clone()
                    },
                    override_valued,
                    basis_unknown: false,
                });
                realization = Some(r);
                let mut segments = vec![(give_qty.clone(), Route::Disposal(r))];
                if give_fee.is_positive() {
                    segments.push((
                        give_fee.clone(),
                        fee_to(Some(r)).route(plan, &give, &give_fee),
                    ));
                }
                plan.spends.extend(route_parts(&give, &parts, segments));
            }
            None => give_unpaid = give_fee.is_positive(),
        }
        let to = fee_to(realization);
        if give_unpaid {
            to.unpaid(plan, &give, &give_fee);
        }
        pay(state, ctx, fact, fees, &to, plan);
        return;
    }

    // A wrap or migration: basis, date and origin carry over to the get asset (§9).
    let Some(parts) = pick(state, ctx, &give, &(&give_qty + &give_fee), fact, plan) else {
        if get_net.is_positive() && !get_blocked {
            plan.block.push(get.clone());
            plan.diagnostics.push(diagnostic(
                DiagnosticKind::BlockedUpstream,
                Severity::Error,
                fact,
                &get,
            ));
        }
        // What the other fees would have carried into is blocked.
        pay(state, ctx, fact, fees, &FeeTo::External, plan);
        return;
    };
    let segments = vec![
        (give_qty.clone(), Route::Pending),
        (give_fee.clone(), Route::External),
    ];
    let mut spends = route_parts(&give, &parts, segments);
    let first = plan.creates.len();
    let groups = if get_blocked {
        for slice in spends.iter_mut().flat_map(|s| &mut s.slices) {
            slice.to = Route::External;
        }
        Vec::new()
    } else {
        carry(&parts, &mut spends, Some(&get_net), |i| {
            Route::Into(vec![(first + i, BigInt::from(1))])
        })
    };
    for (origin, acquired_at, qty) in &groups {
        plan.creates.push(Create {
            scope: get.clone(),
            id: NodeId {
                origin: origin.clone(),
                event: Some(fact.id.clone()),
            },
            qty: qty.clone(),
            acquired_at: acquired_at.clone(),
            fresh: Some(BigRational::zero()),
        });
    }
    // Fees are capitalized across the carried nodes, in proportion to their quantity.
    let to = if get_blocked {
        FeeTo::External
    } else if groups.is_empty() {
        FeeTo::Expense
    } else {
        FeeTo::Into(
            groups
                .iter()
                .enumerate()
                .map(|(i, g)| (first + i, g.2.clone()))
                .collect(),
        )
    };
    if give_fee.is_positive() {
        let fee_route = to.route(plan, &give, &give_fee);
        reroute_tail(&mut spends, &give_qty, &fee_route);
    }
    plan.spends.extend(spends);
    pay(state, ctx, fact, fees, &to, plan);
}

fn transfer_out(state: &State, ctx: &Ctx<'_>, fact: &Fact, t: &Transfer, plan: &mut Plan) {
    let scope = Scope {
        account: t.account.clone(),
        asset: t.asset.clone(),
    };
    let qty = units(state, &t.asset, &t.qty);
    let mut fees = fees_of(state, ctx, fact, None);
    let own_fee = fees.remove(&scope).unwrap_or_default();
    let Some(into) = ctx.links.out_to_in.get(&fact.id) else {
        // Dangling: the nodes leave tracking (§9), and what it paid is an expense.
        match pick(state, ctx, &scope, &(&qty + &own_fee), fact, plan) {
            Some(parts) => {
                let mut segments = vec![(qty.clone(), Route::External)];
                if own_fee.is_positive() {
                    segments.push((
                        own_fee.clone(),
                        FeeTo::Expense.route(plan, &scope, &own_fee),
                    ));
                }
                plan.spends.extend(route_parts(&scope, &parts, segments));
            }
            None if own_fee.is_positive() => {
                FeeTo::Expense.unpaid(plan, &scope, &own_fee);
            }
            None => {}
        }
        pay(state, ctx, fact, fees, &FeeTo::Expense, plan);
        let mut d = diagnostic(
            DiagnosticKind::LeftTracking,
            Severity::Warning,
            fact,
            &scope,
        );
        d.qty = Some(qty);
        plan.diagnostics.push(d);
        return;
    };
    let Body::TransferIn(arriving) = &ctx.facts[into].body else {
        unreachable!("links are validated");
    };
    let in_qty = units(state, &arriving.asset, &arriving.qty);
    let Some(parts) = pick(state, ctx, &scope, &(&qty + &own_fee), fact, plan) else {
        plan.transit_out = Some(TransitOut::Blocked { into: into.clone() });
        pay(state, ctx, fact, fees, &FeeTo::External, plan);
        return;
    };
    if state.is_reporting(&scope) {
        // The reporting currency's basis is its quantity: nothing can carry a fee, or what
        // didn't arrive, into it.
        let carried = (&in_qty).min(&qty).clone();
        let spent = &qty - &carried + &own_fee;
        let mut segments = vec![(carried, Route::Pending)];
        if spent.is_positive() {
            segments.push((spent.clone(), FeeTo::Expense.route(plan, &scope, &spent)));
        }
        let mut spends = route_parts(&scope, &parts, segments);
        let groups = carry(&parts, &mut spends, None, |i| {
            Route::Transit(vec![(i, BigInt::from(1))])
        });
        plan.spends.extend(spends);
        pay(state, ctx, fact, fees, &FeeTo::Expense, plan);
        plan.transit_out = Some(TransitOut::Groups {
            into: into.clone(),
            groups,
            unknown: false,
        });
        return;
    }
    // What arrives carries all the basis: less arriving than left was a network fee (§9), and
    // the fees paid with it are capitalized across what arrives, by quantity.
    let target = (in_qty < qty).then_some(&in_qty);
    let segments = vec![
        (qty.clone(), Route::Pending),
        (own_fee.clone(), Route::External),
    ];
    let mut spends = route_parts(&scope, &parts, segments);
    let groups = carry(&parts, &mut spends, target, |i| {
        Route::Transit(vec![(i, BigInt::from(1))])
    });
    let to = FeeTo::Transit(
        groups
            .iter()
            .enumerate()
            .map(|(i, g)| (i, g.2.clone()))
            .collect(),
    );
    if own_fee.is_positive() {
        let fee_route = to.route(plan, &scope, &own_fee);
        reroute_tail(&mut spends, &qty, &fee_route);
    }
    plan.spends.extend(spends);
    let unknown = pay(state, ctx, fact, fees, &to, plan);
    plan.transit_out = Some(TransitOut::Groups {
        into: into.clone(),
        groups,
        unknown,
    });
}

/// Income (§9.3): an intake at fair value, recognized whatever the scope's state. In the
/// reporting currency the value is the quantity; otherwise it's priced like an exchange, with one
/// side, and is unknown without a price (`missing_price`).
#[allow(clippy::too_many_arguments)]
fn income(
    state: &State,
    ctx: &Ctx<'_>,
    fact: &Fact,
    (account, asset, qty): (&crate::fact::AccountId, &AssetId, &crate::fact::Decimal),
    kind: crate::fact::IncomeKind,
    accrued_at: &Option<Timestamp>,
    valuation: &Option<Amount>,
    plan: &mut Plan,
) {
    let scope = Scope {
        account: account.clone(),
        asset: asset.clone(),
    };
    let units = units(state, asset, qty);
    let rc = &state.reporting_currency;
    let (value, override_valued) = if asset == rc {
        (Some(reporting_value(state, &units)), false)
    } else {
        let received = Amount {
            asset: asset.clone(),
            qty: qty.clone(),
        };
        match ctx
            .prices
            .income(&fact.id, &received, valuation.as_ref(), rc)
        {
            Priced::Known { value, by_user } => (Some(value), by_user),
            unpriced => {
                missing_price(unpriced, fact, &scope, Some(&units), plan);
                (None, false)
            }
        }
    };
    if !state.blocked.contains(&scope) {
        plan.creates.push(Create {
            scope: scope.clone(),
            id: NodeId {
                origin: Origin::Fact(fact.id.clone()),
                event: None,
            },
            qty: units.clone(),
            acquired_at: fact.occurred_at.clone(),
            fresh: value.clone(),
        });
    }
    plan.income = Some(IncomeEntry {
        scope,
        qty: units,
        kind,
        accrued_at: accrued_at.clone(),
        value,
        override_valued,
    });
}

fn transfer_in(state: &State, ctx: &Ctx<'_>, fact: &Fact, t: &Transfer, plan: &mut Plan) {
    let scope = Scope {
        account: t.account.clone(),
        asset: t.asset.clone(),
    };
    let qty = units(state, &t.asset, &t.qty);
    let blocked = state.blocked.contains(&scope);
    let mut unknown = qty.clone();
    if let Some(out) = ctx.links.in_to_out.get(&fact.id) {
        let Body::TransferOut(leaving) = &ctx.facts[out].body else {
            unreachable!("links are validated");
        };
        let out_qty = units(state, &leaving.asset, &leaving.qty);
        unknown = (&qty - &out_qty).max(BigInt::zero());
        plan.transit_in = Some(fact.id.clone());
        match state.transit.get(&fact.id) {
            Some(Transit::Blocked) if !blocked => {
                plan.block.push(scope.clone());
                plan.diagnostics.push(diagnostic(
                    DiagnosticKind::BlockedUpstream,
                    Severity::Error,
                    fact,
                    &scope,
                ));
                return;
            }
            Some(Transit::Groups(groups)) if !blocked => {
                for g in groups {
                    plan.creates.push(Create {
                        scope: scope.clone(),
                        id: NodeId {
                            origin: g.origin.clone(),
                            event: Some(fact.id.clone()),
                        },
                        qty: g.qty.clone(),
                        acquired_at: g.acquired_at.clone(),
                        fresh: g.cost.clone(),
                    });
                }
            }
            _ => {}
        }
    }
    if unknown.is_positive() && !blocked {
        // A dangling transfer in, or more arriving than left: an intake of unknown basis unless
        // declared, except in the reporting currency, whose basis is its quantity (§9).
        let (fresh, declared_at) = intake_basis(state, ctx, fact, &scope, &unknown, None, plan);
        plan.creates.push(Create {
            scope,
            id: NodeId {
                origin: Origin::Fact(fact.id.clone()),
                event: None,
            },
            qty: unknown,
            acquired_at: declared_at.unwrap_or_else(|| fact.occurred_at.clone()),
            fresh,
        });
    }
}

/// What a reorganization of `held` base units of `from` issues of `o`: `ratio` per whole unit,
/// rounded down to whole base units, and whether that was exact (§9.7).
pub(crate) fn issue(state: &State, from: &AssetId, held: &BigInt, o: &Issued) -> (BigInt, bool) {
    let exact = units_value(held, state.scale(from))
        * decimal_value(&o.ratio)
        * BigRational::from_integer(pow10(state.scale(&o.asset)));
    let qty = exact.floor().to_integer();
    let whole = BigRational::from_integer(qty.clone()) == exact;
    (qty, whole)
}

/// What `scope` holds.
fn held(state: &State, scope: &Scope) -> BigInt {
    match state.holdings.get(scope) {
        Some(Holdings::Lots(lots)) => lots.qty().clone(),
        Some(Holdings::Pool(pool)) => pool.qty.clone(),
        None => BigInt::zero(),
    }
}

/// A rebase (§9.6): the scope's nodes are rescaled to the new balance, as a carry-over of the
/// scope into itself: each origin's share by largest remainder, its cost and date kept, its node
/// named by the rebase (an origin allocated nothing gives its cost to the one allocated the
/// most). In the reporting currency, whose cost is its quantity, in a blocked scope, and when
/// nothing is held or nothing would be left, nothing can be rescaled: it's a transfer no link
/// explains (more is an intake, less leaves tracking).
fn rebase(
    state: &State,
    ctx: &Ctx<'_>,
    fact: &Fact,
    account: &AccountId,
    asset: &AssetId,
    delta: &Delta,
    plan: &mut Plan,
) {
    let scope = Scope {
        account: account.clone(),
        asset: asset.clone(),
    };
    let held = held(state, &scope);
    let change = units(state, asset, &delta.qty);
    let after = if delta.increase {
        &held + &change
    } else {
        &held - &change
    };
    let blocked = state.blocked.contains(&scope);
    if blocked || state.is_reporting(&scope) || held.is_zero() || !after.is_positive() {
        let t = Transfer {
            account: account.clone(),
            asset: asset.clone(),
            qty: delta.qty.clone(),
        };
        if delta.increase {
            transfer_in(state, ctx, fact, &t, plan);
        } else {
            transfer_out(state, ctx, fact, &t, plan);
        }
        return;
    }
    let Some(parts) = pick(state, ctx, &scope, &held, fact, plan) else {
        return;
    };
    let mut spends = route_parts(&scope, &parts, vec![(held, Route::Pending)]);
    let first = plan.creates.len();
    let groups = carry(&parts, &mut spends, Some(&after), |i| {
        Route::Into(vec![(first + i, BigInt::from(1))])
    });
    for (origin, acquired_at, qty) in groups {
        plan.creates.push(Create {
            scope: scope.clone(),
            id: NodeId {
                origin,
                event: Some(fact.id.clone()),
            },
            qty,
            acquired_at,
            fresh: Some(BigRational::zero()),
        });
    }
    plan.spends.extend(spends);
}

/// A reorganization (§9.7): every holding of `from`, in every account, is spent whole and
/// replaced. Each output issues `ratio` per whole unit held, rounded down to whole base units per
/// scope (`fractional_output` when that drops anything), split across the holding's origins by
/// largest remainder, each with its date, named by the reorganization; it takes its
/// `basis_fraction` of each origin's cost (an origin issued nothing gives its share to the one
/// issued the most). Cash, and an output in the reporting currency, is a partial disposal: its
/// fraction of the basis is realized against its value. What would go to an output that issues
/// nothing goes to the others, by fraction. Without fractions every output's cost is unknown.
fn reorganization(
    state: &State,
    ctx: &Ctx<'_>,
    fact: &Fact,
    from: &AssetId,
    outputs: &[Issued],
    cash: Option<&Issued>,
    plan: &mut Plan,
) {
    let rc = &state.reporting_currency;
    let issued: Vec<(&Issued, bool)> = outputs
        .iter()
        .map(|o| (o, &o.asset == rc))
        .chain(cash.map(|c| (c, true)))
        .collect();
    let known = issued.iter().all(|(o, _)| o.basis_fraction.is_some());
    let fraction = |o: &Issued| match &o.basis_fraction {
        Some(f) if known => decimal_value(f),
        _ => BigRational::from_integer(BigInt::from(1)),
    };
    let mut scopes: BTreeSet<&Scope> = state.holdings.keys().filter(|s| &s.asset == from).collect();
    scopes.extend(state.blocked.iter().filter(|s| &s.asset == from));
    for scope in scopes {
        let to = |asset: &AssetId| Scope {
            account: scope.account.clone(),
            asset: asset.clone(),
        };
        let held = held(state, scope);
        // A blocked holding, or one waiting for a selection: nothing it issues can be known.
        let parts = if state.blocked.contains(scope) {
            None
        } else if held.is_positive() {
            pick(state, ctx, scope, &held, fact, plan)
        } else {
            continue;
        };
        let Some(parts) = parts else {
            for (o, _) in &issued {
                let out = to(&o.asset);
                if !state.blocked.contains(&out) && !plan.block.contains(&out) {
                    plan.diagnostics.push(diagnostic(
                        DiagnosticKind::BlockedUpstream,
                        Severity::Error,
                        fact,
                        &out,
                    ));
                    plan.block.push(out);
                }
            }
            continue;
        };
        let mut groups: BTreeMap<Origin, (Timestamp, BigInt)> = BTreeMap::new();
        for part in &parts {
            let entry = groups
                .entry(part.origin.clone())
                .or_insert_with(|| (part.acquired_at.clone(), BigInt::zero()));
            entry.0 = entry.0.clone().min(part.acquired_at.clone());
            entry.1 += &part.qty;
        }
        let weights: Vec<BigInt> = groups.values().map(|(_, q)| q.clone()).collect();
        let origins: Vec<&Origin> = groups.keys().collect();
        // For each output that issues something: its fraction, and its route per origin.
        let mut receivers: Vec<(BigRational, Vec<Route>)> = Vec::new();
        let mut realized: Option<usize> = None;
        let mut proceeds = Some(BigRational::zero());
        let mut override_valued = false;
        for (o, is_cash) in &issued {
            let out = to(&o.asset);
            let scale = state.scale(&o.asset);
            let (qty, exact) = issue(state, from, &held, o);
            if !exact {
                plan.diagnostics.push(diagnostic(
                    DiagnosticKind::FractionalOutput,
                    Severity::Warning,
                    fact,
                    &out,
                ));
            }
            if !qty.is_positive() {
                continue;
            }
            let blocked = state.blocked.contains(&out) || plan.block.contains(&out);
            if *is_cash {
                let value = if &o.asset == rc {
                    Some(reporting_value(state, &qty))
                } else {
                    match ctx.prices.price(&fact.id, &o.asset, rc) {
                        Priced::Known { value, by_user } => {
                            override_valued |= by_user;
                            Some(units_value(&qty, scale) * value)
                        }
                        unpriced => {
                            missing_price(unpriced, fact, &out, Some(&qty), plan);
                            None
                        }
                    }
                };
                proceeds = match (proceeds, &value) {
                    (Some(p), Some(v)) => Some(p + v),
                    _ => None,
                };
                if !blocked {
                    plan.creates.push(Create {
                        scope: out,
                        id: NodeId {
                            origin: Origin::Fact(fact.id.clone()),
                            event: None,
                        },
                        qty,
                        acquired_at: fact.occurred_at.clone(),
                        fresh: value,
                    });
                }
                let r = *realized.get_or_insert_with(|| {
                    plan.realize.push(Realize {
                        scope: scope.clone(),
                        qty: held.clone(),
                        proceeds: None,
                        override_valued: false,
                        basis_unknown: !known,
                    });
                    plan.realize.len() - 1
                });
                receivers.push((fraction(o), vec![Route::Disposal(r); origins.len()]));
                continue;
            }
            if blocked {
                receivers.push((fraction(o), vec![Route::External; origins.len()]));
                continue;
            }
            if !known {
                let mut d = diagnostic(DiagnosticKind::UnknownBasis, Severity::Error, fact, &out);
                d.qty = Some(qty.clone());
                plan.diagnostics.push(d);
            }
            let alloc = apportion(&qty, &weights);
            let first = plan.creates.len();
            let mut index = Vec::new();
            for ((origin, (at, _)), q) in groups.iter().zip(&alloc) {
                if q.is_positive() {
                    index.push(Some(plan.creates.len()));
                    plan.creates.push(Create {
                        scope: out.clone(),
                        id: NodeId {
                            origin: origin.clone(),
                            event: Some(fact.id.clone()),
                        },
                        qty: q.clone(),
                        acquired_at: at.clone(),
                        fresh: known.then(BigRational::zero),
                    });
                } else {
                    index.push(None);
                }
            }
            // An origin issued nothing gives its share to the one issued the most.
            let largest = first
                + (0..plan.creates.len() - first)
                    .min_by_key(|&i| (Reverse(&plan.creates[first + i].qty), i))
                    .expect("something was issued");
            let routes = index
                .into_iter()
                .map(|n| Route::Into(vec![(n.unwrap_or(largest), BigInt::from(1))]))
                .collect();
            receivers.push((fraction(o), routes));
        }
        if let Some(r) = realized {
            plan.realize[r].proceeds = proceeds;
            plan.realize[r].override_valued = override_valued;
        }
        // Weights on one denominator; nothing to receive the cost: it leaves tracking. An output
        // whose fraction is 0 still receives its share, 0, so the graph shows where it came from
        // (§7.3); when every fraction is 0, the cost leaves tracking.
        let denominator: BigInt = receivers.iter().map(|(f, _)| f.denom().clone()).product();
        let mut receivers: Vec<(BigInt, Vec<Route>)> = receivers
            .into_iter()
            .map(|(f, routes)| {
                (
                    (f * BigRational::from_integer(denominator.clone())).to_integer(),
                    routes,
                )
            })
            .collect();
        if !receivers.is_empty() && !receivers.iter().any(|(w, _)| w.is_positive()) {
            receivers.push((BigInt::from(1), vec![Route::External; origins.len()]));
        }
        plan.split_unknown |= !known;
        let mut spends = route_parts(scope, &parts, vec![(held.clone(), Route::Pending)]);
        for (part, spend) in parts.iter().zip(spends.iter_mut()) {
            let i = origins
                .iter()
                .position(|o| **o == part.origin)
                .expect("grouped");
            for slice in &mut spend.slices {
                slice.to = if receivers.is_empty() {
                    Route::External
                } else {
                    Route::Split(
                        receivers
                            .iter()
                            .map(|(w, routes)| (routes[i].clone(), w.clone()))
                            .collect(),
                    )
                };
            }
        }
        plan.spends.extend(spends);
    }
}
