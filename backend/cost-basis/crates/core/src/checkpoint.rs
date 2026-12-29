//! Checkpoints (spec §14.1): the fold's whole state at a cut in time, so a later computation can
//! resume from it instead of from zero. A checkpoint is derived data (R2): only the engine version
//! and book that made it can resume from it, and dropping it costs only a recompute.

use crate::fact::{FactId, Timestamp};
use crate::model::{Book, NodeId, Origin, Scope};
use crate::plan::{Holdings, Lot, Pool, PoolPart, State, Transit, TransitGroup};
use num_bigint::BigInt;
use num_rational::BigRational;
use std::collections::{BTreeMap, BTreeSet};

/// The state after folding every fact whose effective time is at or before `cut` (§4: a linked
/// `TransferIn`'s effective time is the later of its own and its `TransferOut`'s). The cut is the
/// effective time of the last fact folded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Checkpoint {
    /// The engine version that made it; only that version resumes from it.
    pub engine: String,
    pub book: Book,
    /// The reporting currency in force at the cut (§10.1): every cost in it is in this currency.
    pub currency: crate::fact::AssetId,
    /// `None` when nothing has been folded.
    pub cut: Option<Timestamp>,
    /// The `known_as_of` it was made under (§13): it holds only facts recorded by then, so it
    /// resumes only under the same one.
    pub known_as_of: Option<Timestamp>,
    /// The next fold position (it breaks FIFO ties between nodes).
    pub next_seq: usize,
    /// Open nodes, by scope, then oldest first.
    pub lots: Vec<CheckpointLot>,
    /// AVG pools, by scope, including empty ones that have a state.
    pub pools: Vec<CheckpointPool>,
    pub blocked: Vec<Scope>,
    /// The elections in force, by target.
    pub elections: Vec<CheckpointElection>,
    /// Quantity that left by a linked transfer out and hasn't arrived, by transfer in.
    pub transit: Vec<CheckpointTransit>,
    /// The balance the facts state, by scope (§12): every scope not at zero.
    pub balances: Vec<CheckpointBalance>,
    /// Every asset used by the cut, by asset as the facts named it: the scale its base units are
    /// in, when it was first used (closes judge a later `asset_info` or `asset_alias` by it,
    /// §13), and the asset it was read as, when aliased (§5).
    pub assets: Vec<CheckpointAsset>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckpointAsset {
    pub asset: crate::fact::AssetId,
    pub scale: u32,
    pub first_use: Timestamp,
    pub alias_of: Option<crate::fact::AssetId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckpointBalance {
    pub scope: Scope,
    /// Base units, negative when more left than came in.
    pub qty: BigInt,
    /// What's held: the same, never below zero.
    pub held: BigInt,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckpointLot {
    pub scope: Scope,
    pub id: NodeId,
    pub qty: BigInt,
    pub cost: Option<BigRational>,
    pub acquired_at: Timestamp,
    pub seq: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckpointPool {
    pub scope: Scope,
    pub state: Option<FactId>,
    pub qty: BigInt,
    pub cost: Option<BigRational>,
    /// The origins it holds, oldest first (FIFO tracking).
    pub parts: Vec<CheckpointPoolPart>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckpointPoolPart {
    pub origin: Origin,
    pub acquired_at: Timestamp,
    pub seq: usize,
    pub qty: BigInt,
}

/// A method election in force: for scopes matching `account` and `asset` (absent = any).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckpointElection {
    pub account: Option<crate::fact::AccountId>,
    pub asset: Option<crate::fact::AssetId>,
    pub method: crate::model::Method,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckpointTransit {
    pub into: FactId,
    /// `None` when the source scope was blocked.
    pub groups: Option<Vec<TransitPart>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransitPart {
    pub origin: Origin,
    pub acquired_at: Timestamp,
    pub qty: BigInt,
    pub cost: Option<BigRational>,
}

pub(crate) fn snapshot(
    state: &State,
    book: &Book,
    cut: Option<Timestamp>,
    next_seq: usize,
    used: &BTreeMap<crate::fact::AssetId, Timestamp>,
    aliases: &BTreeMap<crate::fact::AssetId, crate::fact::AssetId>,
) -> Checkpoint {
    let mut lots = Vec::new();
    let mut pools = Vec::new();
    for (scope, holdings) in &state.holdings {
        match holdings {
            Holdings::Lots(open) => {
                lots.extend(open.fifo().map(|l| CheckpointLot {
                    scope: scope.clone(),
                    id: l.id.clone(),
                    qty: l.qty.clone(),
                    cost: l.cost.clone(),
                    acquired_at: l.acquired_at.clone(),
                    seq: l.seq,
                }));
            }
            Holdings::Pool(p) => pools.push(CheckpointPool {
                scope: scope.clone(),
                state: p.state.clone(),
                qty: p.qty.clone(),
                cost: p.cost.clone(),
                parts: p
                    .parts
                    .iter()
                    .map(|part| CheckpointPoolPart {
                        origin: part.origin.clone(),
                        acquired_at: part.acquired_at.clone(),
                        seq: part.seq,
                        qty: part.qty.clone(),
                    })
                    .collect(),
            }),
        }
    }
    let transit = state
        .transit
        .iter()
        .map(|(into, t)| CheckpointTransit {
            into: into.clone(),
            groups: match t {
                Transit::Blocked => None,
                Transit::Groups(groups) => Some(
                    groups
                        .iter()
                        .map(|g| TransitPart {
                            origin: g.origin.clone(),
                            acquired_at: g.acquired_at.clone(),
                            qty: g.qty.clone(),
                            cost: g.cost.clone(),
                        })
                        .collect(),
                ),
            },
        })
        .collect();
    Checkpoint {
        engine: crate::ENGINE_VERSION.to_owned(),
        book: book.clone(),
        currency: state.reporting_currency.clone(),
        cut,
        known_as_of: None,
        next_seq,
        lots,
        pools,
        blocked: state.blocked.iter().cloned().collect(),
        elections: state
            .elections
            .iter()
            .map(|(t, m)| CheckpointElection {
                account: t.account.clone(),
                asset: t.asset.clone(),
                method: *m,
            })
            .collect(),
        transit,
        balances: state
            .balances
            .iter()
            .map(|(scope, b)| CheckpointBalance {
                scope: scope.clone(),
                qty: b.stated.clone(),
                held: b.held.clone(),
            })
            .collect(),
        assets: used
            .iter()
            .map(|(asset, first_use)| {
                let alias_of = aliases.get(asset).cloned();
                CheckpointAsset {
                    asset: asset.clone(),
                    scale: state.scales[alias_of.as_ref().unwrap_or(asset)],
                    first_use: first_use.clone(),
                    alias_of,
                }
            })
            .collect(),
    }
}

/// Rebuilds the fold's state from a checkpoint (already checked against the request).
pub(crate) fn restore(state: &mut State, checkpoint: &Checkpoint) {
    let mut holdings: BTreeMap<Scope, Holdings> = BTreeMap::new();
    for l in &checkpoint.lots {
        let entry = holdings
            .entry(l.scope.clone())
            .or_insert_with(|| Holdings::Lots(Default::default()));
        if let Holdings::Lots(lots) = entry {
            lots.insert(Lot {
                id: l.id.clone(),
                qty: l.qty.clone(),
                cost: l.cost.clone(),
                acquired_at: l.acquired_at.clone(),
                seq: l.seq,
            });
        }
    }
    for p in &checkpoint.pools {
        holdings.insert(
            p.scope.clone(),
            Holdings::Pool(Pool {
                state: p.state.clone(),
                qty: p.qty.clone(),
                cost: p.cost.clone(),
                parts: p
                    .parts
                    .iter()
                    .map(|part| PoolPart {
                        origin: part.origin.clone(),
                        acquired_at: part.acquired_at.clone(),
                        seq: part.seq,
                        qty: part.qty.clone(),
                    })
                    .collect(),
            }),
        );
    }
    state.holdings = holdings;
    state.balances = checkpoint
        .balances
        .iter()
        .map(|b| {
            let balance = crate::plan::Balance {
                stated: b.qty.clone(),
                held: b.held.clone(),
            };
            (b.scope.clone(), balance)
        })
        .collect();
    state.reporting_currency = checkpoint.currency.clone();
    state.blocked = checkpoint.blocked.iter().cloned().collect::<BTreeSet<_>>();
    state.elections = checkpoint
        .elections
        .iter()
        .map(|e| {
            let target = crate::plan::Target {
                account: e.account.clone(),
                asset: e.asset.clone(),
            };
            (target, e.method)
        })
        .collect();
    state.transit = checkpoint
        .transit
        .iter()
        .map(|t| {
            let transit = match &t.groups {
                None => Transit::Blocked,
                Some(groups) => Transit::Groups(
                    groups
                        .iter()
                        .map(|g| TransitGroup {
                            origin: g.origin.clone(),
                            acquired_at: g.acquired_at.clone(),
                            qty: g.qty.clone(),
                            cost: g.cost.clone(),
                        })
                        .collect(),
                ),
            };
            (t.into.clone(), transit)
        })
        .collect();
}

/// Every asset a checkpoint holds, for validating it against the request's scales.
pub(crate) fn assets(checkpoint: &Checkpoint) -> BTreeSet<&crate::fact::AssetId> {
    let mut assets: BTreeSet<_> = checkpoint.lots.iter().map(|l| &l.scope.asset).collect();
    assets.extend(checkpoint.pools.iter().map(|p| &p.scope.asset));
    assets.extend(checkpoint.blocked.iter().map(|s| &s.asset));
    assets.insert(&checkpoint.currency);
    assets.extend(checkpoint.elections.iter().filter_map(|e| e.asset.as_ref()));
    assets
}

/// The facts a resume from a checkpoint cut at `cut` needs (the input contract, §14): every fact
/// after the cut, every period definition, election and filing election (a later fiscal period
/// is checked against all earlier ones, an election takes effect at its period's start, not when
/// it was written, and a result lists every period its book files), every close and dismissal,
/// every asset info, asset alias and account info (they hold for the whole history), every link, selection,
/// retraction, basis declaration, price observation or fee naming one of those, and every fact
/// those name, closed under both. A retraction counts whenever it was written; one naming only a fact folded
/// before the cut has nothing left to change. The reference for what `ledger` sends; sending more
/// is also correct.
pub fn facts_to_resume<'a>(
    facts: &'a [crate::fact::Fact],
    cut: &Timestamp,
) -> Vec<&'a crate::fact::Fact> {
    use crate::fact::Body;
    let named = |f: &crate::fact::Fact| -> Vec<FactId> {
        match &f.body {
            Body::TransferLink { out, into } => vec![out.clone(), into.clone()],
            Body::LotSelect { spend, .. } => vec![spend.clone()],
            Body::Retract { fact, .. } | Body::Dismiss { fact, .. } => vec![fact.clone()],
            Body::BasisDeclaration { intake, .. } => vec![intake.clone()],
            Body::PriceObservation {
                for_event: Some(event),
                ..
            }
            | Body::Fee {
                for_event: Some(event),
                ..
            } => vec![event.clone()],
            _ => Vec::new(),
        }
    };
    let mut included: BTreeSet<&FactId> = facts
        .iter()
        .filter(|f| {
            &f.occurred_at > cut
                || matches!(
                    f.body,
                    Body::PeriodDefinition { .. }
                        | Body::MethodElection { .. }
                        | Body::ReportingCurrency { .. }
                        | Body::FilingElection { .. }
                        | Body::PeriodClose { .. }
                        | Body::Dismiss { .. }
                        | Body::AssetInfo { .. }
                        | Body::AssetAlias { .. }
                        | Body::AccountInfo { .. }
                )
        })
        .map(|f| &f.id)
        .collect();
    loop {
        let mut grew = false;
        for f in facts {
            let names = named(f);
            if names.is_empty() {
                continue;
            }
            if !included.contains(&f.id) && names.iter().any(|n| included.contains(n)) {
                included.insert(&f.id);
                grew = true;
            }
            if included.contains(&f.id) {
                for target in facts.iter().filter(|t| names.contains(&t.id)) {
                    grew |= included.insert(&target.id);
                }
            }
        }
        if !grew {
            break;
        }
    }
    facts.iter().filter(|f| included.contains(&f.id)).collect()
}
