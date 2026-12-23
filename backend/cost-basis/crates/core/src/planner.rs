//! The neutral planners (spec §9, §10) and the matchers (§8). Each reads the state and returns a
//! plan; nothing here changes the state.
//!
//! Neutral rules this slice settles (each in the spec's decisions log):
//! - A fee is spent like any holding and doesn't realize. Its cost goes into the basis of what the
//!   fill acquires; when nothing non-reporting is acquired, it reduces the proceeds instead; when
//!   neither exists, it leaves tracking as an expense. A fee in the get asset is taken from what
//!   arrives.
//! - A wrap or migration into the reporting currency is a trade: a reporting-currency node's cost
//!   is always its quantity, so basis can't be carried into it.
//! - A linked transfer that arrives with less than left carries all the basis (the difference was
//!   a fee), split across the arriving quantity; in the reporting currency the difference leaves
//!   tracking. One that arrives with more brings the excess as an intake of unknown basis.

use crate::declaration::Declarations;
use crate::fact::{
    Amount, AssetId, Body, Exchange, ExchangeKind, Fact, FactId, Timestamp, Transfer,
};
use crate::model::{Diagnostic, DiagnosticKind, Method, NodeId, Origin, Scope, Severity};
use crate::number::{apportion, decimal_value, to_units, units_value};
use crate::order::Links;
use crate::plan::{
    Create, Holdings, Lot, Plan, Realize, Route, Slice, Source, Spend, State, Transit, TransitOut,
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
        Body::MethodElection { .. } => unreachable!("the core folds elections itself"),
        Body::Retract { .. } => unreachable!("retractions are resolved before the fold"),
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
fn pick(
    state: &State,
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
            let mut order: Vec<(&Lot, BigInt)> = lots.iter().map(|l| (l, l.qty.clone())).collect();
            match state.method_of(scope) {
                Method::Fifo => order.sort_by(|a, b| a.0.fifo_key().cmp(&b.0.fifo_key())),
                Method::Lifo => order.sort_by(|a, b| b.0.fifo_key().cmp(&a.0.fifo_key())),
                Method::Hifo => {
                    let open: BigInt = lots.iter().map(|l| &l.qty).sum();
                    if qty < &open && lots.iter().any(|l| l.cost.is_none()) {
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
                    let unit = |l: &crate::plan::Lot| {
                        l.cost
                            .as_ref()
                            .map(|c| c / BigRational::from_integer(l.qty.clone()))
                    };
                    order.sort_by(|(a, _), (b, _)| {
                        (Reverse(unit(a)), a.fifo_key()).cmp(&(Reverse(unit(b)), b.fifo_key()))
                    });
                }
                Method::SpecId => order = spec_id(state, ctx, scope, qty, fact, plan, order)?,
                Method::Avg => unreachable!("AVG scopes hold a pool"),
            }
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
            for part in &pool.parts {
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
    mut order: Vec<(&'l Lot, BigInt)>,
) -> Option<Vec<(&'l Lot, BigInt)>> {
    order.sort_by(|a, b| a.0.fifo_key().cmp(&b.0.fifo_key()));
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
fn route(scope: &Scope, parts: &[Part], segments: Vec<(BigInt, Route)>) -> Vec<Spend> {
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
    let fee = x
        .fee
        .as_ref()
        .map(|f| (scope(&f.asset), amount_units(state, f)));
    let fee_in_give = fee.as_ref().is_some_and(|(s, _)| s == &give);
    let fee_in_get = !fee_in_give && fee.as_ref().is_some_and(|(s, _)| s == &get);
    let mut get_net = get_qty.clone();
    if fee_in_get {
        get_net -= &fee.as_ref().expect("fee_in_get").1;
    }
    // A fee in the get asset larger than what arrives: the excess is spent from the scope.
    let excess_fee = if get_net.is_negative() {
        -std::mem::take(&mut get_net)
    } else {
        BigInt::zero()
    };
    let give_fee = match (&fee, fee_in_give) {
        (Some((_, q)), true) => q.clone(),
        _ => BigInt::zero(),
    };
    // Fees spent from a scope other than give: a third asset, or the excess in get.
    let other_fee = match &fee {
        Some((s, q)) if !fee_in_give && !fee_in_get => Some((s.clone(), q.clone())),
        _ if excess_fee.is_positive() => Some((get.clone(), excess_fee)),
        _ => None,
    };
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
        let mut realization = None;
        let mut fee_unknown = false;
        let fee_route = |r: Option<usize>| match (intake, r) {
            (Some(n), _) if &x.get.asset != rc => Route::Into(vec![(n, BigInt::from(1))]),
            (_, Some(r)) if &x.give.asset != rc => Route::Deduct(r),
            _ => Route::External,
        };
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
                });
                realization = Some(r);
                let segments = vec![
                    (give_qty.clone(), Route::Disposal(r)),
                    (give_fee.clone(), fee_route(Some(r))),
                ];
                plan.spends.extend(route(&give, &parts, segments));
            }
            None => fee_unknown = give_fee.is_positive(),
        }
        if let Some((fee_scope, fee_qty)) = &other_fee {
            match pick(state, ctx, fee_scope, fee_qty, fact, plan) {
                Some(parts) => {
                    let segments = vec![(fee_qty.clone(), fee_route(realization))];
                    plan.spends.extend(route(fee_scope, &parts, segments));
                }
                None => fee_unknown = true,
            }
        }
        if fee_unknown {
            match fee_route(realization) {
                Route::Into(_) => plan.creates[intake.expect("routed into")].fresh = None,
                Route::Deduct(r) => plan.realize[r].proceeds = None,
                _ => {}
            }
        }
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
        return;
    };
    let segments = vec![(give_qty, Route::Pending), (give_fee, Route::External)];
    let mut spends = route(&give, &parts, segments);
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
    let fee_route = if groups.is_empty() {
        Route::External
    } else {
        Route::Into(
            groups
                .iter()
                .enumerate()
                .map(|(i, g)| (first + i, g.2.clone()))
                .collect(),
        )
    };
    let fee_slices = spends.iter_mut().flat_map(|s| &mut s.slices);
    let mut seen = BigInt::zero();
    let give_qty = amount_units(state, &x.give);
    for slice in fee_slices {
        // The segments were give, then fee: slices past the give quantity are the fee.
        if seen >= give_qty {
            slice.to = fee_route.clone();
        }
        seen += &slice.qty;
    }
    plan.spends.extend(spends);
    if let Some((fee_scope, fee_qty)) = &other_fee {
        match pick(state, ctx, fee_scope, fee_qty, fact, plan) {
            Some(parts) => {
                let segments = vec![(fee_qty.clone(), fee_route.clone())];
                plan.spends.extend(route(fee_scope, &parts, segments));
            }
            None => {
                for create in &mut plan.creates[first..] {
                    create.fresh = None;
                }
            }
        }
    }
}

fn transfer_out(state: &State, ctx: &Ctx<'_>, fact: &Fact, t: &Transfer, plan: &mut Plan) {
    let scope = Scope {
        account: t.account.clone(),
        asset: t.asset.clone(),
    };
    let qty = units(state, &t.asset, &t.qty);
    let Some(into) = ctx.links.out_to_in.get(&fact.id) else {
        // Dangling: the nodes leave tracking (§9).
        if let Some(parts) = pick(state, ctx, &scope, &qty, fact, plan) {
            plan.spends
                .extend(route(&scope, &parts, vec![(qty.clone(), Route::External)]));
        }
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
    let Some(parts) = pick(state, ctx, &scope, &qty, fact, plan) else {
        plan.transit_out = Some(TransitOut::Blocked { into: into.clone() });
        return;
    };
    let (segments, target) = if state.is_reporting(&scope) {
        let carried = (&in_qty).min(&qty).clone();
        let rest = &qty - &carried;
        (
            vec![(carried, Route::Pending), (rest, Route::External)],
            None,
        )
    } else if in_qty < qty {
        (vec![(qty.clone(), Route::Pending)], Some(&in_qty))
    } else {
        (vec![(qty.clone(), Route::Pending)], None)
    };
    let mut spends = route(&scope, &parts, segments);
    let groups = carry(&parts, &mut spends, target, Route::Transit);
    plan.spends.extend(spends);
    plan.transit_out = Some(TransitOut::Groups {
        into: into.clone(),
        groups,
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
