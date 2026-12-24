//! Plans and the state they apply to (spec §7, §10).
//!
//! A planner reads the state and returns a [`Plan`]: data saying which holdings are spent, where
//! each consumed part goes, what is created and what is realized. The core validates the whole
//! plan before changing anything, and computes every cost itself, so conservation holds by
//! construction: each node is spent whole, exactly once, its remainder's cost is the node's cost
//! minus what was consumed, and every consumed cost is routed to exactly one destination.

use crate::fact::{AccountId, AssetId, ExpenseKind, FactId, IncomeKind, Timestamp};
use crate::model::{Diagnostic, Holding, Method, NodeId, Origin, Scope};
use crate::number::{Cost, add, share, units_value};
use num_bigint::BigInt;
use num_rational::BigRational;
use num_traits::{Signed, Zero};
use std::collections::{BTreeMap, BTreeSet};

/// An open lot-based node.
#[derive(Clone, Debug)]
pub(crate) struct Lot {
    pub id: NodeId,
    pub qty: BigInt,
    pub cost: Cost,
    pub acquired_at: Timestamp,
    /// The fold position of the event that created the node's line; a remainder keeps it.
    pub seq: usize,
}

impl Lot {
    /// FIFO's order (§8): `acquired_at`, then origin, then fold position.
    pub fn fifo_key(&self) -> (&Timestamp, &Origin, usize) {
        (&self.acquired_at, &self.id.origin, self.seq)
    }
}

/// An AVG pool's latest state (§8.1). `state` names the event that produced it.
///
/// Cost comes only from the average, C/Q. Alongside it the pool tracks which origins it holds,
/// oldest first (FIFO tracking): a spend takes the oldest origins first, each piece costing
/// qty × C/Q. That keeps origins and dates through transfers and wraps, and lets a switch to a
/// lot-based method split the pool by origin (§8.3). Σ part qty = Q always.
#[derive(Clone, Debug)]
pub(crate) struct Pool {
    pub state: Option<FactId>,
    pub qty: BigInt,
    pub cost: Cost,
    /// One per origin, in FIFO order.
    pub parts: Vec<PoolPart>,
}

/// The quantity of one origin in a pool.
#[derive(Clone, Debug)]
pub(crate) struct PoolPart {
    pub origin: Origin,
    pub acquired_at: Timestamp,
    /// As for a lot: the fold position of the event that started the origin's line here.
    pub seq: usize,
    pub qty: BigInt,
}

impl Pool {
    /// Adds `qty` of `origin`, merging with the origin's part if it has one.
    pub fn take_in(&mut self, origin: Origin, acquired_at: Timestamp, seq: usize, qty: BigInt) {
        if let Some(part) = self.parts.iter_mut().find(|p| p.origin == origin) {
            debug_assert_eq!(part.acquired_at, acquired_at, "one origin, one date");
            part.qty += qty;
            return;
        }
        self.parts.push(PoolPart {
            origin,
            acquired_at,
            seq,
            qty,
        });
        self.parts.sort_by(|a, b| {
            (&a.acquired_at, &a.origin, a.seq).cmp(&(&b.acquired_at, &b.origin, b.seq))
        });
    }
}

#[derive(Clone, Debug)]
pub(crate) enum Holdings {
    Lots(Vec<Lot>),
    Pool(Pool),
}

/// Quantity on its way between the two sides of a linked transfer, grouped by origin.
#[derive(Clone, Debug)]
pub(crate) struct TransitGroup {
    pub origin: Origin,
    pub acquired_at: Timestamp,
    /// Base units arriving at the destination.
    pub qty: BigInt,
    pub cost: Cost,
}

#[derive(Clone, Debug)]
pub(crate) enum Transit {
    Groups(Vec<TransitGroup>),
    /// The source scope was blocked: the destination is blocked too.
    Blocked,
}

/// What a method election covers: every scope matching its account and asset (absent = any).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Target {
    pub account: Option<AccountId>,
    pub asset: Option<AssetId>,
}

#[derive(Debug)]
pub(crate) struct State {
    /// The method before any election.
    pub book_method: Method,
    /// The latest election per target (§8.3).
    pub elections: BTreeMap<Target, Method>,
    pub reporting_currency: AssetId,
    pub scales: BTreeMap<AssetId, u32>,
    pub holdings: BTreeMap<Scope, Holdings>,
    pub blocked: BTreeSet<Scope>,
    /// Keyed by the transfer_in that will receive it.
    pub transit: BTreeMap<FactId, Transit>,
    /// By scope (§12): the balance the facts state, and what's held. Absent: both zero.
    pub balances: BTreeMap<Scope, Balance>,
}

/// A scope's quantities as the facts state them, in base units (§12).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Balance {
    /// What they moved in minus what they moved out: negative after a shortfall.
    pub stated: BigInt,
    /// The same, never below zero: what's held, whatever the method.
    pub held: BigInt,
}

impl State {
    pub fn scale(&self, asset: &AssetId) -> u32 {
        self.scales[asset]
    }

    pub fn is_reporting(&self, scope: &Scope) -> bool {
        scope.asset == self.reporting_currency
    }

    /// The method in force for `scope`: the most specific election covering it (account and
    /// asset, then asset, then account, then the whole book), else the book's.
    pub fn method_of(&self, scope: &Scope) -> Method {
        let account = Some(scope.account.clone());
        let asset = Some(scope.asset.clone());
        [
            (account.clone(), asset.clone()),
            (None, asset),
            (account, None),
            (None, None),
        ]
        .into_iter()
        .find_map(|(account, asset)| self.elections.get(&Target { account, asset }).copied())
        .unwrap_or(self.book_method)
    }
}

/// What a spend consumes from.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Source {
    Node(NodeId),
    /// One origin's part of the scope's pool, at the pool's average cost.
    Pool(Origin),
    /// Quantity beyond what was open (§11): unknown cost, except in the reporting currency.
    Shortfall,
}

/// Where a consumed part's cost goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Route {
    /// Into the basis of realization `i`.
    Disposal(usize),
    /// Subtracted from the proceeds of realization `i`.
    Deduct(usize),
    /// Into created nodes, split in proportion to the weights.
    Into(Vec<(usize, BigInt)>),
    /// Into the plan's transit groups, split in proportion to the weights.
    Transit(Vec<(usize, BigInt)>),
    /// Into the cost of expense `i`: a fee nothing carries (§9.4).
    Expense(usize),
    /// Out of tracking, to an external sink: a dangling transfer out, or into a blocked scope.
    External,
    /// The slice's cost split by weight across other routes (`Disposal`, `Into` or `External`):
    /// a reorganization dividing basis by fraction (§9.7). A disposal's edge is the whole slice.
    Split(Vec<(Route, BigInt)>),
    /// Not decided yet; never valid in a finished plan.
    Pending,
}

#[derive(Clone, Debug)]
pub(crate) struct Slice {
    pub qty: BigInt,
    pub to: Route,
}

#[derive(Clone, Debug)]
pub(crate) struct Spend {
    pub scope: Scope,
    pub from: Source,
    pub slices: Vec<Slice>,
}

#[derive(Clone, Debug)]
pub(crate) struct Create {
    pub scope: Scope,
    pub id: NodeId,
    pub qty: BigInt,
    pub acquired_at: Timestamp,
    /// The node's own cost, before any routed cost is added.
    pub fresh: Cost,
}

#[derive(Clone, Debug)]
pub(crate) struct Realize {
    pub scope: Scope,
    pub qty: BigInt,
    pub proceeds: Cost,
    /// The event was valued by a user's price override (§9.2).
    pub override_valued: bool,
    /// What's realized has no known basis, whatever was routed to it (§9.7: no basis fractions).
    pub basis_unknown: bool,
}

/// Cost leaving tracking as an expense, from `scope`: the slices routed to it, plus `taken` units
/// paid from what arrived before it was held, at their value `fresh`.
#[derive(Clone, Debug)]
pub(crate) struct ExpenseEntry {
    pub scope: Scope,
    pub qty: BigInt,
    pub kind: ExpenseKind,
    pub taken: BigInt,
    pub fresh: Cost,
    /// What was paid couldn't be spent (its scope is blocked): the cost is unknown.
    pub unknown: bool,
}

/// Income an event recognizes (§9.3).
#[derive(Clone, Debug)]
pub(crate) struct IncomeEntry {
    pub scope: Scope,
    pub qty: BigInt,
    pub kind: IncomeKind,
    pub accrued_at: Option<Timestamp>,
    pub value: Cost,
    pub override_valued: bool,
}

#[derive(Clone, Debug)]
pub(crate) enum TransitOut {
    /// Groups (origin, acquired_at, arriving qty) for the transfer_in `into`. `unknown`: a fee
    /// paid as part of the transfer couldn't be spent, so what arrives has unknown cost.
    Groups {
        into: FactId,
        groups: Vec<(Origin, Timestamp, BigInt)>,
        unknown: bool,
    },
    Blocked {
        into: FactId,
    },
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Plan {
    pub spends: Vec<Spend>,
    pub creates: Vec<Create>,
    pub realize: Vec<Realize>,
    pub transit_out: Option<TransitOut>,
    /// The transfer_in whose transit this plan receives.
    pub transit_in: Option<FactId>,
    pub block: Vec<Scope>,
    pub expenses: Vec<ExpenseEntry>,
    pub income: Option<IncomeEntry>,
    pub diagnostics: Vec<Diagnostic>,
}

/// A realization as the fold produces it, before rounding.
#[derive(Clone, Debug)]
pub(crate) struct RawRealization {
    pub event: FactId,
    pub scope: Scope,
    /// The reporting currency its money is in.
    pub currency: AssetId,
    pub qty: BigInt,
    pub proceeds: Cost,
    pub basis: Cost,
    pub edges: Vec<(Holding, BigInt, Cost)>,
    pub override_valued: bool,
}

/// An expense as the fold produces it, before rounding.
#[derive(Clone, Debug)]
pub(crate) struct RawExpense {
    pub event: FactId,
    pub scope: Scope,
    pub currency: AssetId,
    pub qty: BigInt,
    pub kind: ExpenseKind,
    pub cost: Cost,
}

/// What applying a plan produced.
#[derive(Debug, Default)]
pub(crate) struct Applied {
    pub realizations: Vec<RawRealization>,
    pub expenses: Vec<RawExpense>,
    pub income: Option<IncomeEntry>,
}

/// One spend with everything computed: what it consumes, at what cost per slice.
struct Computed {
    edge: Holding,
    slice_costs: Vec<Cost>,
}

fn sum<'a>(costs: impl IntoIterator<Item = &'a Cost>) -> Cost {
    costs
        .into_iter()
        .try_fold(BigRational::zero(), |acc, c| Some(acc + c.as_ref()?))
}

/// Validates `plan` against `state` and applies it, or changes nothing and says why.
pub(crate) fn apply(
    state: &mut State,
    event: &FactId,
    seq: usize,
    plan: Plan,
) -> Result<Applied, String> {
    // Pass 1: validate and compute, without changing anything.
    let mut computed = Vec::with_capacity(plan.spends.len());
    let mut spent: BTreeSet<(&Scope, &Source)> = BTreeSet::new();
    let mut remainders: BTreeSet<(&Scope, NodeId)> = BTreeSet::new();
    for spend in &plan.spends {
        if state.blocked.contains(&spend.scope) {
            return Err(format!("spends in blocked scope {:?}", spend.scope));
        }
        if spend.slices.is_empty() || spend.slices.iter().any(|s| !s.qty.is_positive()) {
            return Err("a spend has an empty or non-positive slice".into());
        }
        let total: BigInt = spend.slices.iter().map(|s| &s.qty).sum();
        let holdings = state.holdings.get(&spend.scope);
        let (edge, cost, whole) = match (&spend.from, holdings) {
            (Source::Node(id), Some(Holdings::Lots(lots))) => {
                let lot = lots
                    .iter()
                    .find(|l| &l.id == id)
                    .ok_or_else(|| format!("{id:?} isn't open in {:?}", spend.scope))?;
                if total < lot.qty {
                    let rest = NodeId {
                        origin: lot.id.origin.clone(),
                        event: Some(event.clone()),
                    };
                    if !remainders.insert((&spend.scope, rest)) {
                        return Err("two remainders of one origin in one scope".into());
                    }
                }
                (Holding::Node(id.clone()), lot.cost.clone(), lot.qty.clone())
            }
            (Source::Pool(origin), Some(Holdings::Pool(pool))) => {
                let state = pool
                    .state
                    .clone()
                    .ok_or_else(|| format!("the pool in {:?} is empty", spend.scope))?;
                let part = pool
                    .parts
                    .iter()
                    .find(|p| &p.origin == origin)
                    .ok_or_else(|| format!("{origin:?} isn't in the pool in {:?}", spend.scope))?;
                if total > part.qty {
                    return Err(format!("overspends {origin:?} in {:?}", spend.scope));
                }
                (Holding::Pool(state), pool.cost.clone(), pool.qty.clone())
            }
            (Source::Shortfall, _) => {
                let id = NodeId {
                    origin: Origin::Shortfall(event.clone()),
                    event: None,
                };
                let cost = state
                    .is_reporting(&spend.scope)
                    .then(|| units_value(&total, state.scale(&spend.scope.asset)));
                (Holding::Node(id), cost, total.clone())
            }
            _ => return Err(format!("{:?} isn't open in {:?}", spend.from, spend.scope)),
        };
        if total > whole {
            return Err(format!("overspends {edge:?} in {:?}", spend.scope));
        }
        if spend.from != Source::Shortfall && !spent.insert((&spend.scope, &spend.from)) {
            return Err(format!("spends {edge:?} twice"));
        }
        let slice_costs = spend
            .slices
            .iter()
            .map(|s| share(&cost, &s.qty, &whole))
            .collect();
        computed.push(Computed { edge, slice_costs });
    }

    // Route every consumed cost.
    let mut create_costs: Vec<Cost> = plan.creates.iter().map(|c| c.fresh.clone()).collect();
    let transit_groups = match &plan.transit_out {
        Some(TransitOut::Groups { groups, .. }) => groups.len(),
        _ => 0,
    };
    let mut transit_costs: Vec<Cost> = vec![Some(BigRational::zero()); transit_groups];
    let mut expense_costs: Vec<Cost> = plan
        .expenses
        .iter()
        .map(|e| e.fresh.clone().filter(|_| !e.unknown))
        .collect();
    let mut basis: Vec<Cost> = vec![Some(BigRational::zero()); plan.realize.len()];
    let mut deduct: Vec<Cost> = vec![Some(BigRational::zero()); plan.realize.len()];
    let mut edges: Vec<Vec<(Holding, BigInt, Cost)>> = vec![Vec::new(); plan.realize.len()];
    let mut expensed: Vec<BigInt> = vec![BigInt::zero(); plan.expenses.len()];
    for (spend, done) in plan.spends.iter().zip(&computed) {
        for (slice, whole_cost) in spend.slices.iter().zip(&done.slice_costs) {
            let routed: Vec<(&Route, Cost)> = match &slice.to {
                Route::Split(parts) => {
                    let total: BigInt = parts.iter().map(|(_, w)| w).sum();
                    if parts.is_empty()
                        || parts.iter().any(|(r, w)| {
                            w.is_negative()
                                || !matches!(
                                    r,
                                    Route::Disposal(_) | Route::Into(_) | Route::External
                                )
                        })
                        || !total.is_positive()
                    {
                        return Err("a Split route without weight, or nesting".into());
                    }
                    parts
                        .iter()
                        .map(|(r, w)| (r, share(whole_cost, w, &total)))
                        .collect()
                }
                to => vec![(to, whole_cost.clone())],
            };
            for (to, cost) in &routed {
                let cost = &cost.clone();
                let bad = || format!("route {:?} is out of range", to);
                match to {
                    Route::Disposal(r) => {
                        let b = basis.get_mut(*r).ok_or_else(bad)?;
                        *b = add(b, cost);
                        let r_scope = &plan.realize[*r].scope;
                        if r_scope != &spend.scope {
                            return Err("a disposal slice from another scope".into());
                        }
                        // A pool's origins are one holding to the reader: one edge per pool state.
                        match edges[*r].last_mut() {
                            Some((h, q, c)) if *h == done.edge => {
                                *q += &slice.qty;
                                *c = add(c, cost);
                            }
                            _ => {
                                edges[*r].push((done.edge.clone(), slice.qty.clone(), cost.clone()))
                            }
                        }
                    }
                    Route::Deduct(r) => {
                        let d = deduct.get_mut(*r).ok_or_else(bad)?;
                        *d = add(d, cost);
                    }
                    Route::Into(weights) => {
                        let total: BigInt = weights.iter().map(|(_, w)| w).sum();
                        if weights.is_empty() || !total.is_positive() {
                            return Err("an Into route without weight".into());
                        }
                        for (n, w) in weights {
                            let c = create_costs.get_mut(*n).ok_or_else(bad)?;
                            *c = add(c, &share(cost, w, &total));
                        }
                    }
                    Route::Transit(weights) => {
                        let total: BigInt = weights.iter().map(|(_, w)| w).sum();
                        if weights.is_empty() || !total.is_positive() {
                            return Err("a Transit route without weight".into());
                        }
                        for (g, w) in weights {
                            let t = transit_costs.get_mut(*g).ok_or_else(bad)?;
                            *t = add(t, &share(cost, w, &total));
                        }
                    }
                    Route::Expense(e) => {
                        let c = expense_costs.get_mut(*e).ok_or_else(bad)?;
                        *c = add(c, cost);
                        if plan.expenses[*e].scope != spend.scope {
                            return Err("an expense slice from another scope".into());
                        }
                        expensed[*e] += &slice.qty;
                    }
                    Route::External => {}
                    Route::Pending => return Err("a slice has no route".into()),
                    Route::Split(_) => unreachable!("split above"),
                }
            }
        }
    }

    for (e, qty) in plan.expenses.iter().zip(&expensed) {
        let mismatch = !e.unknown && qty != &(&e.qty - &e.taken);
        if mismatch || !e.qty.is_positive() {
            return Err(format!(
                "expense in {:?} doesn't match what was spent",
                e.scope
            ));
        }
    }
    for (create, cost) in plan.creates.iter().zip(&create_costs) {
        if state.blocked.contains(&create.scope) {
            return Err(format!("creates in blocked scope {:?}", create.scope));
        }
        if !create.qty.is_positive() {
            return Err("a created node has no quantity".into());
        }
        if state.is_reporting(&create.scope) {
            let value = units_value(&create.qty, state.scale(&create.scope.asset));
            if cost.as_ref() != Some(&value) {
                return Err("a reporting-currency node's cost isn't its quantity".into());
            }
        }
        if state.method_of(&create.scope) != Method::Avg {
            let clash = remainders.contains(&(&create.scope, create.id.clone()))
                || matches!(state.holdings.get(&create.scope), Some(Holdings::Lots(lots))
                    if lots.iter().any(|l| l.id == create.id));
            if clash {
                return Err(format!(
                    "{:?} already exists in {:?}",
                    create.id, create.scope
                ));
            }
        }
    }
    let mut created: BTreeSet<(&Scope, &NodeId)> = BTreeSet::new();
    if !plan
        .creates
        .iter()
        .filter(|c| state.method_of(&c.scope) != Method::Avg)
        .all(|c| created.insert((&c.scope, &c.id)))
    {
        return Err("two created nodes share an ID".into());
    }
    let receives = match &plan.transit_in {
        Some(into) => Some(
            state
                .transit
                .get(into)
                .ok_or_else(|| format!("nothing in transit for {into}"))?,
        ),
        None => None,
    };
    if matches!(receives, Some(Transit::Blocked)) && !plan.creates.is_empty() {
        return Err("creates from a blocked transit".into());
    }

    // Pass 2: apply.
    for (spend, done) in plan.spends.iter().zip(computed) {
        let consumed_qty: BigInt = spend.slices.iter().map(|s| &s.qty).sum();
        let consumed_cost = sum(&done.slice_costs);
        match (&spend.from, state.holdings.get_mut(&spend.scope)) {
            (Source::Node(id), Some(Holdings::Lots(lots))) => {
                let at = lots.iter().position(|l| &l.id == id).expect("validated");
                let lot = lots.remove(at);
                let rest_qty = &lot.qty - &consumed_qty;
                if rest_qty.is_positive() {
                    let rest_cost = match (&lot.cost, &consumed_cost) {
                        (Some(c), Some(used)) => Some(c - used),
                        _ => None,
                    };
                    lots.push(Lot {
                        id: NodeId {
                            origin: lot.id.origin,
                            event: Some(event.clone()),
                        },
                        qty: rest_qty,
                        cost: rest_cost,
                        acquired_at: lot.acquired_at,
                        seq: lot.seq,
                    });
                }
            }
            (Source::Pool(origin), Some(Holdings::Pool(pool))) => {
                let at = pool
                    .parts
                    .iter()
                    .position(|p| &p.origin == origin)
                    .expect("validated");
                pool.parts[at].qty -= &consumed_qty;
                if pool.parts[at].qty.is_zero() {
                    pool.parts.remove(at);
                }
                pool.qty -= &consumed_qty;
                pool.cost = match (&pool.cost, &consumed_cost) {
                    (Some(c), Some(used)) => Some(c - used),
                    _ => None,
                };
                if pool.qty.is_zero() {
                    // Q = 0 starts afresh: C must be exactly 0 (§8.1).
                    assert!(
                        pool.cost.as_ref().is_none_or(Zero::is_zero),
                        "an empty pool kept cost"
                    );
                    pool.cost = Some(BigRational::zero());
                }
                debug_assert_eq!(
                    pool.parts.iter().map(|p| &p.qty).sum::<BigInt>(),
                    pool.qty,
                    "the parts are the pool"
                );
                pool.state = Some(event.clone());
            }
            (Source::Shortfall, _) => {}
            _ => unreachable!("validated"),
        }
    }
    for (create, cost) in plan.creates.into_iter().zip(create_costs) {
        let method = state.method_of(&create.scope);
        let holdings = state
            .holdings
            .entry(create.scope.clone())
            .or_insert_with(|| empty(method));
        match holdings {
            Holdings::Lots(lots) => lots.push(Lot {
                id: create.id,
                qty: create.qty,
                cost,
                acquired_at: create.acquired_at,
                seq,
            }),
            Holdings::Pool(pool) => {
                pool.cost = add(&pool.cost, &cost);
                pool.qty += &create.qty;
                pool.state = Some(event.clone());
                pool.take_in(create.id.origin, create.acquired_at, seq, create.qty);
            }
        }
    }
    if let Some(into) = &plan.transit_in {
        state.transit.remove(into);
    }
    match plan.transit_out {
        Some(TransitOut::Groups {
            into,
            groups,
            unknown,
        }) => {
            let groups = groups
                .into_iter()
                .zip(transit_costs)
                .map(|((origin, acquired_at, qty), cost)| TransitGroup {
                    origin,
                    acquired_at,
                    qty,
                    cost: cost.filter(|_| !unknown),
                })
                .collect();
            state.transit.insert(into, Transit::Groups(groups));
        }
        Some(TransitOut::Blocked { into }) => {
            state.transit.insert(into, Transit::Blocked);
        }
        None => {}
    }
    state.blocked.extend(plan.block);

    let expenses = plan
        .expenses
        .into_iter()
        .zip(expense_costs)
        .map(|(e, cost)| RawExpense {
            event: event.clone(),
            currency: state.reporting_currency.clone(),
            scope: e.scope,
            qty: e.qty,
            kind: e.kind,
            cost,
        })
        .collect();
    let realizations = plan
        .realize
        .into_iter()
        .zip(basis)
        .zip(deduct)
        .zip(edges)
        .map(|(((r, basis), deduct), edges)| RawRealization {
            event: event.clone(),
            currency: state.reporting_currency.clone(),
            proceeds: match (&r.proceeds, &deduct) {
                (Some(p), Some(d)) => Some(p - d),
                _ => None,
            },
            scope: r.scope,
            qty: r.qty,
            override_valued: r.override_valued,
            basis: basis.filter(|_| !r.basis_unknown),
            edges: if r.basis_unknown {
                edges.into_iter().map(|(h, q, _)| (h, q, None)).collect()
            } else {
                edges
            },
        })
        .collect();
    Ok(Applied {
        realizations,
        expenses,
        income: plan.income,
    })
}

/// A scope's holdings before anything enters it.
pub(crate) fn empty(method: Method) -> Holdings {
    match method {
        Method::Avg => Holdings::Pool(Pool {
            state: None,
            qty: BigInt::zero(),
            cost: Some(BigRational::zero()),
            parts: Vec::new(),
        }),
        _ => Holdings::Lots(Vec::new()),
    }
}

/// A method election takes effect (§8.3), as the event `event`. Every scope whose method changes
/// is converted on the spot; scopes that don't exist yet start with the new method. A scope that
/// holds nothing is dropped rather than converted.
///
/// - Between lot-based methods nothing changes: only the matcher does.
/// - Lots → AVG: the lots merge into a pool, Q = Σ qty and C = Σ cost, keeping their origins.
/// - AVG → lots: one lot per origin the pool tracks, costing C × q/Q exactly, so Σ qty = Q and
///   Σ cost = C. Each keeps its origin's date and fold position; its node is named by the
///   election. A regime may later choose another split.
pub(crate) fn elect(state: &mut State, event: &FactId, target: Target, method: Method) {
    let before: Vec<(Scope, Method)> = state
        .holdings
        .keys()
        .map(|s| (s.clone(), state.method_of(s)))
        .collect();
    state.elections.insert(target, method);
    for (scope, old) in before {
        let new = state.method_of(&scope);
        let holdings = state.holdings.get_mut(&scope).expect("listed above");
        match (holdings, old == Method::Avg, new == Method::Avg) {
            (Holdings::Lots(lots), false, true) => {
                let mut lots: Vec<Lot> = std::mem::take(lots);
                lots.sort_by(|a, b| a.fifo_key().cmp(&b.fifo_key()));
                let mut pool = Pool {
                    state: None,
                    qty: BigInt::zero(),
                    cost: Some(BigRational::zero()),
                    parts: Vec::new(),
                };
                for lot in lots {
                    pool.qty += &lot.qty;
                    pool.cost = add(&pool.cost, &lot.cost);
                    pool.take_in(lot.id.origin, lot.acquired_at, lot.seq, lot.qty);
                }
                // Converting nothing leaves nothing: an empty holding isn't in a checkpoint, so
                // creating one here would make a resumed fold differ from a full one.
                if pool.qty.is_positive() {
                    pool.state = Some(event.clone());
                    state.holdings.insert(scope, Holdings::Pool(pool));
                } else {
                    state.holdings.remove(&scope);
                }
            }
            (Holdings::Pool(pool), true, false) => {
                let lots = pool
                    .parts
                    .iter()
                    .map(|p| Lot {
                        id: NodeId {
                            origin: p.origin.clone(),
                            event: Some(event.clone()),
                        },
                        qty: p.qty.clone(),
                        cost: share(&pool.cost, &p.qty, &pool.qty),
                        acquired_at: p.acquired_at.clone(),
                        seq: p.seq,
                    })
                    .collect::<Vec<_>>();
                if lots.is_empty() {
                    state.holdings.remove(&scope);
                } else {
                    state.holdings.insert(scope, Holdings::Lots(lots));
                }
            }
            (_, false, false) | (_, true, true) => {}
            _ => unreachable!("a scope's holdings match its method"),
        }
    }
}
