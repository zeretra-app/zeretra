//! Plans and the state they apply to (spec §7, §10).
//!
//! A planner reads the state and returns a [`Plan`]: data saying which holdings are spent, where
//! each consumed part goes, what is created and what is realized. The core validates the whole
//! plan before changing anything, and computes every cost itself, so conservation holds by
//! construction: each node is spent whole, exactly once, its remainder's cost is the node's cost
//! minus what was consumed, and every consumed cost is routed to exactly one destination.

use crate::fact::{AccountId, AssetId, ExpenseKind, FactId, IncomeKind, Timestamp};
use crate::model::{Destination, Diagnostic, Holding, Method, NodeId, Origin, Scope};
use crate::number::{Cost, add, divide, units_value};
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
    /// FIFO's order (§8): `acquired_at`, then origin, then fold position, then node.
    pub fn fifo_key(&self) -> FifoKey {
        FifoKey(
            self.acquired_at.clone(),
            self.id.origin.clone(),
            self.seq,
            self.id.clone(),
        )
    }

    /// Its cost per base unit, `None` when unknown: HIFO's order.
    fn unit(&self) -> Cost {
        self.cost
            .as_ref()
            .map(|c| c / BigRational::from_integer(self.qty.clone()))
    }
}

/// A lot's place in FIFO's order: `acquired_at`, origin, fold position, then the node itself, so
/// no two lots tie.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct FifoKey(Timestamp, Origin, usize, NodeId);

/// A scope's open lots, indexed for every order a method reads them in: FIFO's (and so LIFO's),
/// and HIFO's (highest unit cost first, then FIFO's; an unknown cost last). A spend reads only
/// the lots it takes, so it costs the logarithm of what's open, not all of it.
#[derive(Clone, Debug, Default)]
pub(crate) struct Lots {
    by_fifo: BTreeMap<FifoKey, Lot>,
    by_id: BTreeMap<NodeId, FifoKey>,
    hifo: BTreeSet<(std::cmp::Reverse<Cost>, FifoKey)>,
    qty: BigInt,
    unknown: usize,
}

impl Lots {
    pub fn is_empty(&self) -> bool {
        self.by_fifo.is_empty()
    }

    pub fn get(&self, id: &NodeId) -> Option<&Lot> {
        self.by_id.get(id).map(|k| &self.by_fifo[k])
    }

    pub fn contains(&self, id: &NodeId) -> bool {
        self.by_id.contains_key(id)
    }

    pub fn insert(&mut self, lot: Lot) {
        let key = lot.fifo_key();
        self.qty += &lot.qty;
        self.unknown += usize::from(lot.cost.is_none());
        self.hifo
            .insert((std::cmp::Reverse(lot.unit()), key.clone()));
        self.by_id.insert(lot.id.clone(), key.clone());
        let replaced = self.by_fifo.insert(key, lot);
        debug_assert!(replaced.is_none(), "one lot per node");
    }

    pub fn remove(&mut self, id: &NodeId) -> Option<Lot> {
        let key = self.by_id.remove(id)?;
        let lot = self.by_fifo.remove(&key).expect("indexed");
        self.qty -= &lot.qty;
        self.unknown -= usize::from(lot.cost.is_none());
        self.hifo.remove(&(std::cmp::Reverse(lot.unit()), key));
        Some(lot)
    }

    /// In FIFO's order; reversed, LIFO's.
    pub fn fifo(&self) -> impl DoubleEndedIterator<Item = &Lot> {
        self.by_fifo.values()
    }

    /// In HIFO's order.
    pub fn hifo(&self) -> impl Iterator<Item = &Lot> {
        self.hifo.iter().map(|(_, k)| &self.by_fifo[k])
    }

    /// Everything open.
    pub fn qty(&self) -> &BigInt {
        &self.qty
    }

    /// Whether any lot's cost is unknown.
    pub fn any_unknown(&self) -> bool {
        self.unknown > 0
    }

    /// Every lot, in FIFO's order, leaving none.
    pub fn take(&mut self) -> Vec<Lot> {
        let lots = std::mem::take(&mut self.by_fifo).into_values().collect();
        *self = Lots::default();
        lots
    }

    /// Every lot's cost, changed by `f`.
    pub fn restate(&mut self, f: impl Fn(&Cost) -> Cost) {
        let lots = self.take();
        for mut lot in lots {
            lot.cost = f(&lot.cost);
            self.insert(lot);
        }
    }
}

impl FromIterator<Lot> for Lots {
    fn from_iter<I: IntoIterator<Item = Lot>>(lots: I) -> Self {
        let mut out = Lots::default();
        for lot in lots {
            out.insert(lot);
        }
        out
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
    pub parts: Parts,
}

/// A pool's parts, one per origin, indexed in FIFO's order (`acquired_at`, origin, fold
/// position) and by origin, so an intake or a spend costs the logarithm of how many it holds.
#[derive(Clone, Debug, Default)]
pub(crate) struct Parts {
    by_order: BTreeMap<(Timestamp, Origin, usize), PoolPart>,
    by_origin: BTreeMap<Origin, (Timestamp, Origin, usize)>,
}

impl Parts {
    /// In FIFO's order.
    pub fn iter(&self) -> impl Iterator<Item = &PoolPart> {
        self.by_order.values()
    }

    pub fn get(&self, origin: &Origin) -> Option<&PoolPart> {
        self.by_origin.get(origin).map(|k| &self.by_order[k])
    }

    /// Adds `qty` of `origin`, merging with the origin's part if it has one.
    fn take_in(&mut self, origin: Origin, acquired_at: Timestamp, seq: usize, qty: BigInt) {
        if let Some(key) = self.by_origin.get(&origin) {
            let part = self.by_order.get_mut(key).expect("indexed");
            debug_assert_eq!(part.acquired_at, acquired_at, "one origin, one date");
            part.qty += qty;
            return;
        }
        let key = (acquired_at.clone(), origin.clone(), seq);
        self.by_origin.insert(origin.clone(), key.clone());
        self.by_order.insert(
            key,
            PoolPart {
                origin,
                acquired_at,
                seq,
                qty,
            },
        );
    }

    /// Takes `qty` of `origin` out, dropping its part when nothing is left.
    pub fn take_out(&mut self, origin: &Origin, qty: &BigInt) {
        let key = self.by_origin.get(origin).expect("validated").clone();
        let part = self.by_order.get_mut(&key).expect("indexed");
        part.qty -= qty;
        if part.qty.is_zero() {
            self.by_order.remove(&key);
            self.by_origin.remove(origin);
        }
    }
}

impl FromIterator<PoolPart> for Parts {
    fn from_iter<I: IntoIterator<Item = PoolPart>>(parts: I) -> Self {
        let mut out = Parts::default();
        for p in parts {
            out.take_in(p.origin, p.acquired_at, p.seq, p.qty);
        }
        out
    }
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
        self.parts.take_in(origin, acquired_at, seq, qty);
    }
}

#[derive(Clone, Debug)]
pub(crate) enum Holdings {
    Lots(Lots),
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
    /// A `Split` route's weights aren't basis fractions (a reorganization without them, §9.7):
    /// what each destination takes is unknown.
    pub split_unknown: bool,
}

/// A node as the graph records it, before rounding (§7).
#[derive(Clone, Debug)]
pub(crate) struct RawNode {
    pub event: FactId,
    pub scope: Scope,
    pub holding: Holding,
    pub qty: BigInt,
    pub currency: AssetId,
    pub cost: Cost,
    pub acquired_at: Option<Timestamp>,
    pub parent: Option<Holding>,
}

/// A flow as the graph records it, before rounding.
#[derive(Clone, Debug)]
pub(crate) struct RawFlow {
    pub event: FactId,
    pub scope: Scope,
    pub from: Holding,
    pub qty: BigInt,
    pub currency: AssetId,
    pub to: Vec<(Destination, Cost)>,
}

#[derive(Clone, Debug)]
pub(crate) struct RawRestated {
    pub event: FactId,
    pub scope: Scope,
    pub holding: Holding,
    pub currency: AssetId,
    pub cost: Cost,
}

/// What the fold adds to the graph (§7), in fold order.
#[derive(Clone, Debug, Default)]
pub(crate) struct RawGraph {
    pub nodes: Vec<RawNode>,
    pub flows: Vec<RawFlow>,
    pub restated: Vec<RawRestated>,
}

impl RawGraph {
    /// Appends one event's part, in the graph's order: by scope, then holding; a flow's
    /// destinations by destination, and flows from one holding to the same destinations merged.
    pub fn append(&mut self, event: RawGraph) {
        let RawGraph {
            mut nodes,
            flows,
            mut restated,
        } = event;
        nodes.sort_by(|a, b| (&a.scope, &a.holding).cmp(&(&b.scope, &b.holding)));
        restated.sort_by(|a, b| (&a.scope, &a.holding).cmp(&(&b.scope, &b.holding)));
        let mut merged: Vec<RawFlow> = Vec::new();
        for mut flow in flows {
            flow.to.sort_by(|a, b| a.0.cmp(&b.0));
            let mut to: Vec<(Destination, Cost)> = Vec::new();
            for (d, c) in flow.to {
                match to.last_mut() {
                    Some((last, cost)) if *last == d => *cost = add(cost, &c),
                    _ => to.push((d, c)),
                }
            }
            flow.to = to;
            let same = merged.iter_mut().find(|m| {
                m.scope == flow.scope
                    && m.from == flow.from
                    && m.to.len() == flow.to.len()
                    && m.to.iter().zip(&flow.to).all(|(a, b)| a.0 == b.0)
            });
            match same {
                Some(m) => {
                    m.qty += &flow.qty;
                    for (a, b) in m.to.iter_mut().zip(&flow.to) {
                        a.1 = add(&a.1, &b.1);
                    }
                }
                None => merged.push(flow),
            }
        }
        let key = |f: &RawFlow| {
            (
                f.scope.clone(),
                f.from.clone(),
                f.to.iter().map(|(d, _)| d.clone()).collect::<Vec<_>>(),
            )
        };
        merged.sort_by_key(key);
        self.nodes.extend(nodes);
        self.flows.extend(merged);
        self.restated.extend(restated);
    }
}

/// Records the graph while applying: `arriving` gives the scope a transit group is on its way to.
pub(crate) struct Record<'a> {
    pub arriving: &'a dyn Fn(&FactId) -> Scope,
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
    /// What the event adds to the graph, when recording.
    pub graph: RawGraph,
}

/// One spend with everything computed: what it consumes, at what cost per slice.
struct Computed {
    edge: Holding,
    slice_costs: Vec<Cost>,
    /// Per slice: where its cost went, for the graph.
    parts: Vec<Vec<(Destination, Cost)>>,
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
    record: Option<&Record<'_>>,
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
                    .get(id)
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
                    .get(origin)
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
        let slice_costs = divide(&cost, spend.slices.iter().map(|s| &s.qty), &whole);
        computed.push(Computed {
            edge,
            slice_costs,
            parts: Vec::new(),
        });
    }
    // An event may spend a pool as several origins: their slices are all parts of the pool's one
    // whole, divided together, so the slice that empties it takes exactly what's left.
    let pooled: BTreeSet<&Scope> = plan
        .spends
        .iter()
        .filter(|s| matches!(s.from, Source::Pool(_)))
        .map(|s| &s.scope)
        .collect();
    for scope in pooled {
        let Some(Holdings::Pool(pool)) = state.holdings.get(scope) else {
            continue;
        };
        let at: Vec<usize> = (0..plan.spends.len())
            .filter(|&i| {
                &plan.spends[i].scope == scope && matches!(plan.spends[i].from, Source::Pool(_))
            })
            .collect();
        let slices = at
            .iter()
            .flat_map(|&i| plan.spends[i].slices.iter().map(|s| &s.qty));
        let mut costs = divide(&pool.cost, slices, &pool.qty).into_iter();
        for &i in &at {
            for c in computed[i].slice_costs.iter_mut() {
                *c = costs.next().expect("one per slice");
            }
        }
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
    // Where a created node's cost ends up: the node, or the pool state the event leaves.
    let into_created = |n: usize| -> Destination {
        let c = &plan.creates[n];
        let holding = if state.method_of(&c.scope) == Method::Avg {
            Holding::Pool(event.clone())
        } else {
            Holding::Node(c.id.clone())
        };
        Destination::Holding {
            scope: c.scope.clone(),
            holding,
        }
    };
    let in_transit = |g: usize| -> Option<Destination> {
        let (Some(rec), Some(TransitOut::Groups { into, groups, .. })) =
            (record, &plan.transit_out)
        else {
            return None;
        };
        Some(Destination::Holding {
            scope: (rec.arriving)(into),
            holding: Holding::Transit {
                into: into.clone(),
                origin: groups.get(g)?.0.clone(),
            },
        })
    };
    let mut parts_of: Vec<Vec<Vec<(Destination, Cost)>>> = Vec::new();
    for (spend, done) in plan.spends.iter().zip(&computed) {
        let mut slice_parts = Vec::new();
        for (slice, whole_cost) in spend.slices.iter().zip(&done.slice_costs) {
            let mut parts: Vec<(Destination, Cost)> = Vec::new();
            let split = matches!(slice.to, Route::Split(_));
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
                    let costs = divide(whole_cost, parts.iter().map(|(_, w)| w), &total);
                    parts.iter().map(|(r, _)| r).zip(costs).collect()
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
                        let known = !plan.realize[*r].basis_unknown;
                        parts.push((
                            Destination::Realization(r_scope.clone()),
                            cost.clone().filter(|_| known),
                        ));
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
                        parts.push((
                            Destination::Proceeds(plan.realize[*r].scope.clone()),
                            cost.clone(),
                        ));
                    }
                    Route::Into(weights) => {
                        let total: BigInt = weights.iter().map(|(_, w)| w).sum();
                        if weights.is_empty() || !total.is_positive() {
                            return Err("an Into route without weight".into());
                        }
                        let costs = divide(cost, weights.iter().map(|(_, w)| w), &total);
                        for ((n, _), part) in weights.iter().zip(costs) {
                            let c = create_costs.get_mut(*n).ok_or_else(bad)?;
                            *c = add(c, &part);
                            parts.push((into_created(*n), part));
                        }
                    }
                    Route::Transit(weights) => {
                        let total: BigInt = weights.iter().map(|(_, w)| w).sum();
                        if weights.is_empty() || !total.is_positive() {
                            return Err("a Transit route without weight".into());
                        }
                        let costs = divide(cost, weights.iter().map(|(_, w)| w), &total);
                        for ((g, _), part) in weights.iter().zip(costs) {
                            let t = transit_costs.get_mut(*g).ok_or_else(bad)?;
                            *t = add(t, &part);
                            if let Some(d) = in_transit(*g) {
                                parts.push((d, part));
                            }
                        }
                    }
                    Route::Expense(e) => {
                        let c = expense_costs.get_mut(*e).ok_or_else(bad)?;
                        *c = add(c, cost);
                        if plan.expenses[*e].scope != spend.scope {
                            return Err("an expense slice from another scope".into());
                        }
                        expensed[*e] += &slice.qty;
                        parts.push((Destination::Expense(spend.scope.clone()), cost.clone()));
                    }
                    Route::External => parts.push((Destination::Sink, cost.clone())),
                    Route::Pending => return Err("a slice has no route".into()),
                    Route::Split(_) => unreachable!("split above"),
                }
            }
            if split && plan.split_unknown {
                for part in &mut parts {
                    part.1 = None;
                }
            }
            slice_parts.push(parts);
        }
        parts_of.push(slice_parts);
    }
    for (done, parts) in computed.iter_mut().zip(parts_of) {
        done.parts = parts;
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
                    if lots.contains(&create.id));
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

    // The graph (§7): what arrives from transit, and the pools as they were.
    let mut graph = RawGraph::default();
    let currency = state.reporting_currency.clone();
    let mut pools_before: BTreeMap<Scope, (Option<FactId>, BigInt, Cost)> = BTreeMap::new();
    if let Some(rec) = record {
        if let (Some(into), Some(Transit::Groups(groups))) = (&plan.transit_in, receives) {
            let scope = (rec.arriving)(into);
            for g in groups {
                let n = plan.creates.iter().position(|c| {
                    c.scope == scope
                        && c.id.origin == g.origin
                        && c.id.event.as_ref() == Some(event)
                });
                graph.flows.push(RawFlow {
                    event: event.clone(),
                    scope: scope.clone(),
                    from: Holding::Transit {
                        into: into.clone(),
                        origin: g.origin.clone(),
                    },
                    qty: g.qty.clone(),
                    currency: currency.clone(),
                    to: vec![(n.map_or(Destination::Sink, into_created), g.cost.clone())],
                });
            }
        }
        let pooled = plan
            .spends
            .iter()
            .filter(|s| matches!(s.from, Source::Pool(_)))
            .map(|s| &s.scope)
            .chain(
                plan.creates
                    .iter()
                    .filter(|c| state.method_of(&c.scope) == Method::Avg)
                    .map(|c| &c.scope),
            );
        for scope in pooled {
            let before = match state.holdings.get(scope) {
                Some(Holdings::Pool(p)) => (p.state.clone(), p.qty.clone(), p.cost.clone()),
                _ => (None, BigInt::zero(), Some(BigRational::zero())),
            };
            pools_before.insert(scope.clone(), before);
        }
    }
    let mut shortfalls: BTreeMap<Scope, BigInt> = BTreeMap::new();

    // Pass 2: apply.
    for (spend, done) in plan.spends.iter().zip(computed) {
        let consumed_qty: BigInt = spend.slices.iter().map(|s| &s.qty).sum();
        let consumed_cost = sum(&done.slice_costs);
        if record.is_some() {
            for (slice, to) in spend.slices.iter().zip(done.parts) {
                graph.flows.push(RawFlow {
                    event: event.clone(),
                    scope: spend.scope.clone(),
                    from: done.edge.clone(),
                    qty: slice.qty.clone(),
                    currency: currency.clone(),
                    to,
                });
            }
        }
        match (&spend.from, state.holdings.get_mut(&spend.scope)) {
            (Source::Node(id), Some(Holdings::Lots(lots))) => {
                let lot = lots.remove(id).expect("validated");
                let rest_qty = &lot.qty - &consumed_qty;
                if rest_qty.is_positive() {
                    let rest_cost = match (&lot.cost, &consumed_cost) {
                        (Some(c), Some(used)) => Some(c - used),
                        _ => None,
                    };
                    let rest = NodeId {
                        origin: lot.id.origin.clone(),
                        event: Some(event.clone()),
                    };
                    if record.is_some() {
                        let holding = Holding::Node(rest.clone());
                        graph.flows.push(RawFlow {
                            event: event.clone(),
                            scope: spend.scope.clone(),
                            from: Holding::Node(lot.id.clone()),
                            qty: rest_qty.clone(),
                            currency: currency.clone(),
                            to: vec![(
                                Destination::Holding {
                                    scope: spend.scope.clone(),
                                    holding: holding.clone(),
                                },
                                rest_cost.clone(),
                            )],
                        });
                        graph.nodes.push(RawNode {
                            event: event.clone(),
                            scope: spend.scope.clone(),
                            holding,
                            qty: rest_qty.clone(),
                            currency: currency.clone(),
                            cost: rest_cost.clone(),
                            acquired_at: Some(lot.acquired_at.clone()),
                            parent: Some(Holding::Node(lot.id.clone())),
                        });
                    }
                    lots.insert(Lot {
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
                pool.parts.take_out(origin, &consumed_qty);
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
            (Source::Shortfall, _) => {
                *shortfalls.entry(spend.scope.clone()).or_default() += &consumed_qty;
            }
            _ => unreachable!("validated"),
        }
    }
    if record.is_some() {
        for (scope, qty) in shortfalls {
            let cost = state
                .is_reporting(&scope)
                .then(|| units_value(&qty, state.scale(&scope.asset)));
            graph.nodes.push(RawNode {
                event: event.clone(),
                holding: Holding::Node(NodeId {
                    origin: Origin::Shortfall(event.clone()),
                    event: None,
                }),
                scope,
                qty,
                currency: currency.clone(),
                cost,
                acquired_at: None,
                parent: None,
            });
        }
    }
    // What's left of each pool before anything enters it.
    let pool_rests: BTreeMap<Scope, (BigInt, Cost)> = pools_before
        .keys()
        .map(|scope| match state.holdings.get(scope) {
            Some(Holdings::Pool(p)) => (scope.clone(), (p.qty.clone(), p.cost.clone())),
            _ => (scope.clone(), (BigInt::zero(), Some(BigRational::zero()))),
        })
        .collect();
    for (create, cost) in plan.creates.into_iter().zip(create_costs) {
        let method = state.method_of(&create.scope);
        if record.is_some() && method != Method::Avg {
            graph.nodes.push(RawNode {
                event: event.clone(),
                scope: create.scope.clone(),
                holding: Holding::Node(create.id.clone()),
                qty: create.qty.clone(),
                currency: currency.clone(),
                cost: cost.clone(),
                acquired_at: Some(create.acquired_at.clone()),
                parent: None,
            });
        }
        let holdings = state
            .holdings
            .entry(create.scope.clone())
            .or_insert_with(|| empty(method));
        match holdings {
            Holdings::Lots(lots) => lots.insert(Lot {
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
    // Each pool the event touched: the state before it is spent whole, what was left of it
    // flowing into the state the event leaves, if that holds anything.
    for (scope, (before, before_qty, _)) in &pools_before {
        let Some(Holdings::Pool(pool)) = state.holdings.get(scope) else {
            continue;
        };
        let previous = before
            .as_ref()
            .filter(|_| before_qty.is_positive())
            .map(|p| Holding::Pool(p.clone()));
        let (rest_qty, rest_cost) = &pool_rests[scope];
        let after = Holding::Pool(event.clone());
        if let Some(p) = &previous
            && rest_qty.is_positive()
        {
            graph.flows.push(RawFlow {
                event: event.clone(),
                scope: scope.clone(),
                from: p.clone(),
                qty: rest_qty.clone(),
                currency: currency.clone(),
                to: vec![(
                    Destination::Holding {
                        scope: scope.clone(),
                        holding: after.clone(),
                    },
                    rest_cost.clone(),
                )],
            });
        }
        if pool.qty.is_positive() {
            graph.nodes.push(RawNode {
                event: event.clone(),
                scope: scope.clone(),
                holding: after,
                qty: pool.qty.clone(),
                currency: currency.clone(),
                cost: pool.cost.clone(),
                acquired_at: None,
                parent: previous,
            });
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
            let groups: Vec<TransitGroup> = groups
                .into_iter()
                .zip(transit_costs)
                .map(|((origin, acquired_at, qty), cost)| TransitGroup {
                    origin,
                    acquired_at,
                    qty,
                    cost: cost.filter(|_| !unknown),
                })
                .collect();
            if let Some(rec) = record {
                let scope = (rec.arriving)(&into);
                graph.nodes.extend(groups.iter().map(|g| RawNode {
                    event: event.clone(),
                    scope: scope.clone(),
                    holding: Holding::Transit {
                        into: into.clone(),
                        origin: g.origin.clone(),
                    },
                    qty: g.qty.clone(),
                    currency: currency.clone(),
                    cost: g.cost.clone(),
                    acquired_at: Some(g.acquired_at.clone()),
                    parent: None,
                }));
            }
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
        graph,
    })
}

/// A scope's holdings before anything enters it.
pub(crate) fn empty(method: Method) -> Holdings {
    match method {
        Method::Avg => Holdings::Pool(Pool {
            state: None,
            qty: BigInt::zero(),
            cost: Some(BigRational::zero()),
            parts: Parts::default(),
        }),
        _ => Holdings::Lots(Lots::default()),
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
///
/// When `record`, returns what the conversions add to the graph: each lot flows whole into the
/// pool state, or the pool state into the lots.
pub(crate) fn elect(
    state: &mut State,
    event: &FactId,
    target: Target,
    method: Method,
    record: bool,
) -> RawGraph {
    let before: Vec<(Scope, Method)> = state
        .holdings
        .keys()
        .map(|s| (s.clone(), state.method_of(s)))
        .collect();
    state.elections.insert(target, method);
    let mut graph = RawGraph::default();
    let currency = state.reporting_currency.clone();
    for (scope, old) in before {
        let new = state.method_of(&scope);
        let holdings = state.holdings.get_mut(&scope).expect("listed above");
        match (holdings, old == Method::Avg, new == Method::Avg) {
            (Holdings::Lots(lots), false, true) => {
                let lots: Vec<Lot> = lots.take();
                let mut pool = Pool {
                    state: None,
                    qty: BigInt::zero(),
                    cost: Some(BigRational::zero()),
                    parts: Parts::default(),
                };
                let into = Destination::Holding {
                    scope: scope.clone(),
                    holding: Holding::Pool(event.clone()),
                };
                for lot in lots {
                    if record {
                        graph.flows.push(RawFlow {
                            event: event.clone(),
                            scope: scope.clone(),
                            from: Holding::Node(lot.id.clone()),
                            qty: lot.qty.clone(),
                            currency: currency.clone(),
                            to: vec![(into.clone(), lot.cost.clone())],
                        });
                    }
                    pool.qty += &lot.qty;
                    pool.cost = add(&pool.cost, &lot.cost);
                    pool.take_in(lot.id.origin, lot.acquired_at, lot.seq, lot.qty);
                }
                // Converting nothing leaves nothing: an empty holding isn't in a checkpoint, so
                // creating one here would make a resumed fold differ from a full one.
                if pool.qty.is_positive() {
                    pool.state = Some(event.clone());
                    if record {
                        graph.nodes.push(RawNode {
                            event: event.clone(),
                            scope: scope.clone(),
                            holding: Holding::Pool(event.clone()),
                            qty: pool.qty.clone(),
                            currency: currency.clone(),
                            cost: pool.cost.clone(),
                            acquired_at: None,
                            parent: None,
                        });
                    }
                    state.holdings.insert(scope, Holdings::Pool(pool));
                } else {
                    state.holdings.remove(&scope);
                }
            }
            (Holdings::Pool(pool), true, false) => {
                let costs = divide(&pool.cost, pool.parts.iter().map(|p| &p.qty), &pool.qty);
                let lots = pool
                    .parts
                    .iter()
                    .zip(costs)
                    .map(|(p, cost)| Lot {
                        id: NodeId {
                            origin: p.origin.clone(),
                            event: Some(event.clone()),
                        },
                        qty: p.qty.clone(),
                        cost,
                        acquired_at: p.acquired_at.clone(),
                        seq: p.seq,
                    })
                    .collect::<Vec<_>>();
                if lots.is_empty() {
                    state.holdings.remove(&scope);
                } else {
                    if record {
                        let state_id = pool.state.clone().expect("a non-empty pool has a state");
                        graph.flows.push(RawFlow {
                            event: event.clone(),
                            scope: scope.clone(),
                            from: Holding::Pool(state_id),
                            qty: pool.qty.clone(),
                            currency: currency.clone(),
                            to: lots
                                .iter()
                                .map(|l| {
                                    let to = Destination::Holding {
                                        scope: scope.clone(),
                                        holding: Holding::Node(l.id.clone()),
                                    };
                                    (to, l.cost.clone())
                                })
                                .collect(),
                        });
                        graph.nodes.extend(lots.iter().map(|l| RawNode {
                            event: event.clone(),
                            scope: scope.clone(),
                            holding: Holding::Node(l.id.clone()),
                            qty: l.qty.clone(),
                            currency: currency.clone(),
                            cost: l.cost.clone(),
                            acquired_at: Some(l.acquired_at.clone()),
                            parent: None,
                        }));
                    }
                    state
                        .holdings
                        .insert(scope, Holdings::Lots(lots.into_iter().collect()));
                }
            }
            (_, false, false) | (_, true, true) => {}
            _ => unreachable!("a scope's holdings match its method"),
        }
    }
    graph
}
