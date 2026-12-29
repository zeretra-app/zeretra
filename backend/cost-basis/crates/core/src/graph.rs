//! Checks a graph against the rules it's built by (spec §7.2, §7.3): what a validator outside the
//! engine can run on any result, and what the tests run on every one.

use crate::fact::FactId;
use crate::model::{ComputeResult, Destination, Flow, Holding, Money, Scope};
use num_bigint::BigInt;
use num_rational::BigRational;
use num_traits::Zero;
use std::collections::{BTreeMap, BTreeSet};

type Key<'a> = (&'a Scope, &'a Holding);

/// What flowed into a realization, or what it consumed: quantity and exact cost per holding.
type Consumed<'a> =
    BTreeMap<(&'a FactId, &'a Scope), BTreeMap<&'a Holding, (BigInt, Option<BigRational>)>>;

/// Checks the graph of `result`, a computation from zero with `output: full` (or one cut anywhere
/// and its resumes: their graphs and lists appended, the last one's open holdings and checkpoint),
/// against its realizations, open holdings, diagnostics and what's in transit at the end:
///
/// - every node is created once, and every flow comes from a node and goes to nodes its event
///   created, or to the event's realizations, expenses or proceeds;
/// - every node is spent whole, exactly once: its flows are all at one event, their quantities add
///   up to its quantity and their exact costs to its cost, in its currency then (the latest
///   restatement before). A transit group realized at a change of reporting currency is restated
///   in place, at every such change it waits through, and spent once more when it arrives;
/// - a remainder's parent is the node whose flow made it; a pool state's parent is the state of
///   its scope spent at its event, if one was;
/// - what flows into each realization is its edges (so its basis, when known);
/// - every node not spent is open, at its cost, unless its scope is blocked; a transit group not
///   spent is in transit, at its cost.
pub fn verify(result: &ComputeResult) -> Result<(), Vec<String>> {
    let Some(graph) = &result.graph else {
        return Err(vec!["no graph: the output isn't full".into()]);
    };
    let (realizations, open, diagnostics) =
        (&result.realizations, &result.open, &result.diagnostics);
    let mut problems = Vec::new();
    let mut nodes: BTreeMap<Key<'_>, &crate::model::GraphNode> = BTreeMap::new();
    for n in &graph.nodes {
        if nodes.insert((&n.scope, &n.holding), n).is_some() {
            problems.push(format!("{:?} in {:?} is created twice", n.holding, n.scope));
        }
    }
    let mut flows: BTreeMap<Key<'_>, Vec<&Flow>> = BTreeMap::new();
    for f in &graph.flows {
        flows.entry((&f.scope, &f.from)).or_default().push(f);
        if !nodes.contains_key(&(&f.scope, &f.from)) {
            problems.push(format!(
                "a flow at {} from {:?}, which isn't a node",
                f.event, f.from
            ));
        }
        for part in &f.to {
            if let Destination::Holding { scope, holding } = &part.to {
                match nodes.get(&(scope, holding)) {
                    Some(n) if n.event == f.event => {}
                    _ => problems.push(format!(
                        "a flow at {} into {holding:?}, which its event didn't create",
                        f.event
                    )),
                }
            }
        }
    }
    let mut restated: BTreeMap<Key<'_>, Vec<(usize, &crate::model::Restated)>> = BTreeMap::new();
    for (i, r) in graph.restated.iter().enumerate() {
        if !nodes.contains_key(&(&r.scope, &r.holding)) {
            problems.push(format!(
                "{:?} is restated at {} but isn't a node",
                r.holding, r.event
            ));
        }
        restated
            .entry((&r.scope, &r.holding))
            .or_default()
            .push((i, r));
    }

    let blocked: BTreeSet<&Scope> = diagnostics
        .iter()
        .filter(|d| d.blocks())
        .filter_map(|d| d.scope.as_ref())
        .collect();
    let open: BTreeMap<Key<'_>, &crate::model::Open> =
        open.iter().map(|o| ((&o.scope, &o.holding), o)).collect();
    let in_transit: BTreeMap<Holding, Option<BigRational>> = result
        .checkpoint
        .transit
        .iter()
        .flat_map(|t| {
            t.groups.iter().flatten().map(|g| {
                let holding = Holding::Transit {
                    into: t.into.clone(),
                    origin: g.origin.clone(),
                };
                (holding, g.cost.clone())
            })
        })
        .collect();
    let exact = |m: &Option<Money>| m.as_ref().map(|m| m.exact.clone());

    for (key, node) in &nodes {
        let rs = restated.get(key).map(Vec::as_slice).unwrap_or_default();
        // Its currency and cost at `event`: the latest restatement before it.
        let at = |event: Option<&FactId>| {
            let limit = event
                .and_then(|e| rs.iter().find(|(_, r)| &r.event == e))
                .map_or(usize::MAX, |(i, _)| *i);
            rs.iter()
                .rfind(|(i, r)| *i < limit && Some(&r.event) != event)
                .map_or((&node.currency, exact(&node.cost)), |(_, r)| {
                    (&r.currency, exact(&r.cost))
                })
        };
        let mut events: Vec<&FactId> = Vec::new();
        for f in flows.get(key).into_iter().flatten() {
            if events.last() != Some(&&f.event) {
                if events.contains(&&f.event) {
                    problems.push(format!("{key:?} is spent at {} twice, apart", f.event));
                }
                events.push(&f.event);
            }
        }
        let in_place = |e: &FactId| {
            rs.iter().any(|(_, r)| &r.event == e)
                && flows[key].iter().filter(|f| &f.event == e).all(|f| {
                    f.to.iter()
                        .all(|p| matches!(p.to, Destination::Realization(_)))
                })
        };
        match events.as_slice() {
            [] | [_] => {}
            // Realized in place at every switch to its currency it waits through (§10.1).
            [before @ .., _]
                if matches!(node.holding, Holding::Transit { .. })
                    && before.iter().all(|e| in_place(e)) => {}
            _ => problems.push(format!("{key:?} is spent at several events: {events:?}")),
        }
        for e in &events {
            let spent: Vec<&&Flow> = flows[key].iter().filter(|f| &f.event == *e).collect();
            let qty: BigInt = spent.iter().map(|f| &f.qty).sum();
            if qty != node.qty {
                problems.push(format!(
                    "{key:?} at {e}: flows of {qty}, a node of {}",
                    node.qty
                ));
            }
            let (currency, cost) = at(Some(e));
            if spent.iter().any(|f| &f.currency != currency) {
                problems.push(format!("{key:?} at {e}: a flow in another currency"));
            }
            let parts: Vec<Option<BigRational>> = spent
                .iter()
                .flat_map(|f| f.to.iter().map(|p| exact(&p.cost)))
                .collect();
            match (&cost, parts.iter().cloned().collect::<Option<Vec<_>>>()) {
                (Some(c), Some(ps)) => {
                    let total = ps.into_iter().fold(BigRational::zero(), |a, b| a + b);
                    if &total != c {
                        problems.push(format!("{key:?} at {e}: flows cost {total}, the node {c}"));
                    }
                }
                (None, _) if parts.iter().any(Option::is_some) => {
                    problems.push(format!("{key:?} at {e}: a known share of an unknown cost"))
                }
                _ => {}
            }
        }
        match &node.parent {
            Some(parent @ Holding::Node(_)) => {
                let made = flows.get(&(key.0, parent)).is_some_and(|fs| {
                    fs.iter().any(|f| {
                        f.event == node.event
                            && f.to.iter().any(|p| {
                                p.to == Destination::Holding {
                                    scope: key.0.clone(),
                                    holding: key.1.clone(),
                                }
                            })
                    })
                });
                if !made {
                    problems.push(format!("{key:?}: no flow from its parent {parent:?}"));
                }
            }
            Some(parent @ Holding::Pool(_)) => {
                let spent_here = flows
                    .get(&(key.0, parent))
                    .is_some_and(|fs| fs.iter().all(|f| f.event == node.event));
                if !nodes.contains_key(&(key.0, parent)) || !spent_here {
                    problems.push(format!("{key:?}: its parent {parent:?} wasn't spent at it"));
                }
            }
            Some(other) => problems.push(format!("{key:?}: a parent {other:?}")),
            None => {}
        }
        // Quantity carried in comes from somewhere: a flow at its event from its origin (a node
        // or transit group of it, or a pool, which holds origins), unless it was reopened at a
        // change of reporting currency, where a node of its origin was realized in its scope.
        if let (Holding::Node(id), None) = (key.1, &node.parent)
            && id.event.is_some()
        {
            let of_origin = |h: &Holding| match h {
                Holding::Node(n) => n.origin == id.origin,
                Holding::Transit { origin, .. } => *origin == id.origin,
                Holding::Pool(_) => true,
            };
            let here = Destination::Holding {
                scope: key.0.clone(),
                holding: key.1.clone(),
            };
            let fed = graph.flows.iter().any(|f| {
                f.event == node.event && of_origin(&f.from) && f.to.iter().any(|p| p.to == here)
            });
            let reopened = graph.flows.iter().any(|f| {
                f.event == node.event
                    && &f.scope == key.0
                    && matches!(&f.from, Holding::Node(n) if n.origin == id.origin)
                    && f.to
                        .iter()
                        .all(|p| p.to == Destination::Realization(key.0.clone()))
            }) && graph
                .restated
                .iter()
                .all(|r| r.event != node.event || r.currency == node.currency);
            if !fed && !reopened {
                problems.push(format!("{key:?}: carried in from nothing"));
            }
        }
        if let Holding::Pool(_) = key.1 {
            // The state it replaced: one of its scope's, spent at its event.
            let replaced: Vec<&Holding> = flows
                .iter()
                .filter(|((scope, from), fs)| {
                    *scope == key.0
                        && matches!(from, Holding::Pool(_))
                        && *from != key.1
                        && fs.iter().any(|f| f.event == node.event)
                })
                .map(|((_, from), _)| *from)
                .collect();
            if replaced.len() > 1 || replaced.first().copied() != node.parent.as_ref() {
                problems.push(format!(
                    "{key:?}: its parent is {:?}, the state spent at it {replaced:?}",
                    node.parent
                ));
            }
        }
        let transit = matches!(node.holding, Holding::Transit { .. });
        let unspent = events.is_empty() || (transit && events.len() == 1 && in_place(events[0]));
        match open.get(key) {
            Some(o) => {
                let (currency, cost) = at(None);
                if !unspent
                    || o.qty != node.qty
                    || exact(&o.cost) != cost
                    || &o.currency != currency
                {
                    problems.push(format!("{key:?}: open, but not as the graph has it"));
                }
            }
            None if unspent && transit => {
                if in_transit.get(key.1) != Some(&at(None).1) {
                    problems.push(format!("{key:?} isn't spent, nor in transit at its cost"));
                }
            }
            None if unspent && !blocked.contains(key.0) => {
                problems.push(format!("{key:?} isn't spent, nor open"));
            }
            None => {}
        }
    }
    for key in open.keys() {
        if !nodes.contains_key(key) {
            problems.push(format!("{key:?} is open but isn't a node"));
        }
    }
    for holding in in_transit.keys() {
        if !nodes.iter().any(|((_, h), _)| *h == holding) {
            problems.push(format!("{holding:?} is in transit but isn't a node"));
        }
    }

    // What flows into each realization is what it consumed.
    let mut into: Consumed<'_> = BTreeMap::new();
    for f in &graph.flows {
        for p in &f.to {
            if let Destination::Realization(scope) = &p.to {
                let entry = into
                    .entry((&f.event, scope))
                    .or_default()
                    .entry(&f.from)
                    .or_insert((BigInt::zero(), Some(BigRational::zero())));
                entry.0 += &f.qty;
                entry.1 = match (&entry.1, exact(&p.cost)) {
                    (Some(a), Some(b)) => Some(a + b),
                    _ => None,
                };
            }
        }
    }
    // A realization is named by its event and scope. At a change of reporting currency, what
    // arrives in a scope is realized apart from what it holds: both are one destination.
    let mut realized: Consumed<'_> = BTreeMap::new();
    for r in realizations {
        let edges = realized.entry((&r.event, &r.scope)).or_default();
        for e in &r.edges {
            let entry = edges
                .entry(&e.from)
                .or_insert((BigInt::zero(), Some(BigRational::zero())));
            entry.0 += &e.qty;
            entry.1 = match (&entry.1, exact(&e.cost)) {
                (Some(a), Some(b)) => Some(a + b),
                _ => None,
            };
        }
    }
    for ((event, scope), edges) in &realized {
        let flowed = into.get(&(*event, *scope)).cloned().unwrap_or_default();
        if &flowed != edges {
            problems.push(format!(
                "the realization at {event} in {scope:?}: its flows aren't its edges"
            ));
        }
    }
    for f in &graph.flows {
        for p in &f.to {
            let needs = match &p.to {
                Destination::Realization(s) | Destination::Proceeds(s) => Some(s),
                _ => None,
            };
            if let Some(s) = needs
                && !realized.contains_key(&(&f.event, s))
            {
                problems.push(format!(
                    "a flow at {} into a realization that isn't",
                    f.event
                ));
            }
        }
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems)
    }
}
