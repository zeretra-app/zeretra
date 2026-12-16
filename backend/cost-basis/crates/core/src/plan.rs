//! Plans and the state they apply to (spec §7, §10).
//!
//! A planner reads the state and returns a [`Plan`]: data saying which holdings are spent, where
//! each consumed part goes, what is created and what is realized. The core validates the whole
//! plan before changing anything, and computes every cost itself, so conservation holds by
//! construction: each node is spent whole, exactly once, its remainder's cost is the node's cost
//! minus what was consumed, and every consumed cost is routed to exactly one destination.

use crate::fact::{AssetId, FactId, Timestamp};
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
#[derive(Clone, Debug)]
pub(crate) struct Pool {
    pub state: Option<FactId>,
    pub qty: BigInt,
    pub cost: Cost,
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

#[derive(Debug)]
pub(crate) struct State {
    pub method: Method,
    pub reporting_currency: AssetId,
    pub scales: BTreeMap<AssetId, u32>,
    pub holdings: BTreeMap<Scope, Holdings>,
    pub blocked: BTreeSet<Scope>,
    /// Keyed by the transfer_in that will receive it.
    pub transit: BTreeMap<FactId, Transit>,
}

impl State {
    pub fn scale(&self, asset: &AssetId) -> u32 {
        self.scales[asset]
    }

    pub fn is_reporting(&self, scope: &Scope) -> bool {
        scope.asset == self.reporting_currency
    }
}

/// What a spend consumes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Source {
    Node(NodeId),
    Pool,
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
    /// Into transit group `i` of the plan's transit.
    Transit(usize),
    /// Out of tracking: an external sink or an expense.
    External,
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
}

#[derive(Clone, Debug)]
pub(crate) enum TransitOut {
    /// Groups (origin, acquired_at, arriving qty) for the transfer_in `into`.
    Groups {
        into: FactId,
        groups: Vec<(Origin, Timestamp, BigInt)>,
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
    pub diagnostics: Vec<Diagnostic>,
}

/// A realization as the fold produces it, before rounding.
#[derive(Clone, Debug)]
pub(crate) struct RawRealization {
    pub event: FactId,
    pub scope: Scope,
    pub qty: BigInt,
    pub proceeds: Cost,
    pub basis: Cost,
    pub edges: Vec<(Holding, BigInt, Cost)>,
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
) -> Result<Vec<RawRealization>, String> {
    // Pass 1: validate and compute, without changing anything.
    let mut computed = Vec::with_capacity(plan.spends.len());
    let mut spent: BTreeSet<(&Scope, Holding)> = BTreeSet::new();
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
            (Source::Pool, Some(Holdings::Pool(pool))) => {
                let state = pool
                    .state
                    .clone()
                    .ok_or_else(|| format!("the pool in {:?} is empty", spend.scope))?;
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
        if spend.from != Source::Shortfall && !spent.insert((&spend.scope, edge.clone())) {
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
    let mut basis: Vec<Cost> = vec![Some(BigRational::zero()); plan.realize.len()];
    let mut deduct: Vec<Cost> = vec![Some(BigRational::zero()); plan.realize.len()];
    let mut edges: Vec<Vec<(Holding, BigInt, Cost)>> = vec![Vec::new(); plan.realize.len()];
    for (spend, done) in plan.spends.iter().zip(&computed) {
        for (slice, cost) in spend.slices.iter().zip(&done.slice_costs) {
            let bad = || format!("route {:?} is out of range", slice.to);
            match &slice.to {
                Route::Disposal(r) => {
                    let b = basis.get_mut(*r).ok_or_else(bad)?;
                    *b = add(b, cost);
                    let r_scope = &plan.realize[*r].scope;
                    if r_scope != &spend.scope {
                        return Err("a disposal slice from another scope".into());
                    }
                    edges[*r].push((done.edge.clone(), slice.qty.clone(), cost.clone()));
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
                Route::Transit(g) => {
                    let t = transit_costs.get_mut(*g).ok_or_else(bad)?;
                    *t = add(t, cost);
                }
                Route::External => {}
                Route::Pending => return Err("a slice has no route".into()),
            }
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
        if state.method != Method::Avg {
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
    if state.method != Method::Avg
        && !plan
            .creates
            .iter()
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
            (Source::Pool, Some(Holdings::Pool(pool))) => {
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
                pool.state = Some(event.clone());
            }
            (Source::Shortfall, _) => {}
            _ => unreachable!("validated"),
        }
    }
    let method = state.method;
    for (create, cost) in plan.creates.into_iter().zip(create_costs) {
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
                pool.qty += create.qty;
                pool.state = Some(event.clone());
            }
        }
    }
    if let Some(into) = &plan.transit_in {
        state.transit.remove(into);
    }
    match plan.transit_out {
        Some(TransitOut::Groups { into, groups }) => {
            let groups = groups
                .into_iter()
                .zip(transit_costs)
                .map(|((origin, acquired_at, qty), cost)| TransitGroup {
                    origin,
                    acquired_at,
                    qty,
                    cost,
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

    Ok(plan
        .realize
        .into_iter()
        .zip(basis)
        .zip(deduct)
        .zip(edges)
        .map(|(((r, basis), deduct), edges)| RawRealization {
            event: event.clone(),
            proceeds: match (&r.proceeds, &deduct) {
                (Some(p), Some(d)) => Some(p - d),
                _ => None,
            },
            scope: r.scope,
            qty: r.qty,
            basis,
            edges,
        })
        .collect())
}

/// A scope's holdings before anything enters it.
pub(crate) fn empty(method: Method) -> Holdings {
    match method {
        Method::Avg => Holdings::Pool(Pool {
            state: None,
            qty: BigInt::zero(),
            cost: Some(BigRational::zero()),
        }),
        _ => Holdings::Lots(Vec::new()),
    }
}
