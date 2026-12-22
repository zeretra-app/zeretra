//! Properties every book must hold (spec §22), over random histories: determinism whatever the
//! input order, a reporting-currency gain of exactly 0, quantity and cost conservation, every
//! method agreeing when all intakes share one unit cost, and rounded edges summing to the basis.

use proptest::prelude::*;
use std::collections::BTreeMap;
use zeretra_cost_basis_core::{
    AccountId, Amount, AssetId, BigInt, BigRational, Body, Book, Checkpoint, ComputeRequest,
    ComputeResult, Decimal, DiagnosticKind, Exchange, ExchangeKind, Fact, FactId, Method,
    PeriodKind, Scope, Selected, Timestamp, Transfer, compute, facts_to_resume,
};

const METHODS: [Method; 5] = [
    Method::Fifo,
    Method::Lifo,
    Method::Hifo,
    Method::Avg,
    Method::SpecId,
];

/// The methods that never wait for input: Spec ID without selections blocks.
const AUTOMATIC: [Method; 4] = [Method::Fifo, Method::Lifo, Method::Hifo, Method::Avg];

#[derive(Clone, Debug)]
enum Op {
    /// USD arrives unlinked: its basis is its quantity.
    Fund { acct: usize, cents: u64 },
    Buy {
        acct: usize,
        units: u64,
        cents_each: u64,
    },
    Sell {
        acct: usize,
        units: u64,
        cents_each: u64,
    },
    /// XYZ moves between the accounts, linked; `lost` units are a fee on the way. The in is
    /// stamped `delay` seconds after the out (before it when negative: causality reorders it).
    Move {
        from: usize,
        units: u64,
        lost: u64,
        delay: i64,
    },
    /// XYZ arrives unlinked: unknown basis.
    Gift { acct: usize, units: u64 },
    /// XYZ leaves unlinked.
    Withdraw { acct: usize, units: u64 },
}

fn op(price: Option<u64>, gifts: bool, lossy: bool) -> impl Strategy<Value = Op> {
    let cents = move || match price {
        Some(p) => Just(p).boxed(),
        None => (1u64..50_000).boxed(),
    };
    let mut ops = vec![
        (0usize..2, 1u64..1_000_000)
            .prop_map(|(acct, cents)| Op::Fund { acct, cents })
            .boxed(),
        (0usize..2, 1u64..50, cents())
            .prop_map(|(acct, units, cents_each)| Op::Buy {
                acct,
                units,
                cents_each,
            })
            .boxed(),
        (0usize..2, 1u64..50, cents())
            .prop_map(|(acct, units, cents_each)| Op::Sell {
                acct,
                units,
                cents_each,
            })
            .boxed(),
        (
            0usize..2,
            1u64..50,
            if lossy { 0u64..3 } else { 0u64..1 },
            -9i64..10,
        )
            .prop_map(|(from, units, lost, delay)| Op::Move {
                from,
                units,
                lost: lost.min(units - 1),
                delay,
            })
            .boxed(),
    ];
    if gifts {
        ops.push(
            (0usize..2, 1u64..50)
                .prop_map(|(acct, units)| Op::Gift { acct, units })
                .boxed(),
        );
        ops.push(
            (0usize..2, 1u64..20)
                .prop_map(|(acct, units)| Op::Withdraw { acct, units })
                .boxed(),
        );
    }
    proptest::strategy::Union::new(ops)
}

fn history(price: Option<u64>, gifts: bool, lossy: bool) -> impl Strategy<Value = Vec<Op>> {
    prop::collection::vec(op(price, gifts, lossy), 1..40)
}

fn id(text: String) -> FactId {
    FactId::new(text).unwrap()
}

fn account(i: usize) -> AccountId {
    AccountId::new(format!("acct-{i}")).unwrap()
}

fn usd() -> AssetId {
    AssetId::new("USD").unwrap()
}

fn xyz() -> AssetId {
    AssetId::new("XYZ").unwrap()
}

fn at(i: usize) -> Timestamp {
    Timestamp::parse(&format!(
        "2026-01-01T{:02}:{:02}:{:02}.000000Z",
        i / 3600,
        i / 60 % 60,
        i % 60
    ))
    .unwrap()
}

fn cents(c: u64) -> Decimal {
    Decimal::parse(&format!("{}.{:02}", c / 100, c % 100)).unwrap()
}

fn whole(u: u64) -> Decimal {
    Decimal::parse(&u.to_string()).unwrap()
}

fn fact(i: usize, suffix: &str, body: Body) -> Fact {
    Fact {
        id: id(format!("f{i:03}{suffix}")),
        occurred_at: at(i * 10),
        source: "test".into(),
        source_sequence: None,
        body,
    }
}

fn facts(ops: &[Op]) -> Vec<Fact> {
    let mut out = Vec::new();
    for (i, op) in ops.iter().enumerate() {
        let trade = |acct: usize, give: Amount, get: Amount| {
            Body::Exchange(Exchange {
                account: account(acct),
                give,
                get,
                fee: None,
                valuation: None,
                kind: ExchangeKind::Trade,
            })
        };
        let amount = |asset: AssetId, qty: Decimal| Amount { asset, qty };
        match *op {
            Op::Fund { acct, cents: c } => out.push(fact(
                i,
                "",
                Body::TransferIn(Transfer {
                    account: account(acct),
                    asset: usd(),
                    qty: cents(c),
                }),
            )),
            Op::Buy {
                acct,
                units,
                cents_each,
            } => out.push(fact(
                i,
                "",
                trade(
                    acct,
                    amount(usd(), cents(units * cents_each)),
                    amount(xyz(), whole(units)),
                ),
            )),
            Op::Sell {
                acct,
                units,
                cents_each,
            } => out.push(fact(
                i,
                "",
                trade(
                    acct,
                    amount(xyz(), whole(units)),
                    amount(usd(), cents(units * cents_each)),
                ),
            )),
            Op::Move {
                from,
                units,
                lost,
                delay,
            } => {
                let side = |acct, units| Transfer {
                    account: account(acct),
                    asset: xyz(),
                    qty: whole(units),
                };
                out.push(fact(i, "o", Body::TransferOut(side(from, units))));
                let mut arriving = fact(i, "i", Body::TransferIn(side(1 - from, units - lost)));
                arriving.occurred_at = at((i as i64 * 10 + delay).max(0) as usize);
                out.push(arriving);
                out.push(fact(
                    i,
                    "l",
                    Body::TransferLink {
                        out: id(format!("f{i:03}o")),
                        into: id(format!("f{i:03}i")),
                    },
                ));
            }
            Op::Gift { acct, units } => out.push(fact(
                i,
                "",
                Body::TransferIn(Transfer {
                    account: account(acct),
                    asset: xyz(),
                    qty: whole(units),
                }),
            )),
            Op::Withdraw { acct, units } => out.push(fact(
                i,
                "",
                Body::TransferOut(Transfer {
                    account: account(acct),
                    asset: xyz(),
                    qty: whole(units),
                }),
            )),
        }
    }
    out
}

fn request(method: Method, facts: Vec<Fact>) -> ComputeRequest {
    ComputeRequest {
        book: Book {
            method,
            reporting_currency: usd(),
            regime: "neutral".into(),
        },
        assets: BTreeMap::from([(usd(), 2), (xyz(), 0)]),
        facts,
        as_of: None,
        checkpoint: None,
    }
}

/// Period definitions: (occurred_at, start, length, fiscal), in seconds into the history. Short
/// histories and short periods, so fiscal ones often overlap and often touch.
fn periods(ops: usize) -> impl Strategy<Value = Vec<Fact>> {
    let span = ops * 10 + 10;
    prop::collection::vec((0..span, 0..span, 1..span, any::<bool>()), 0..6).prop_map(|ps| {
        ps.into_iter()
            .enumerate()
            .map(|(n, (occurred, start, length, fiscal))| Fact {
                id: id(format!("p{n}")),
                occurred_at: at(occurred),
                source: "test".into(),
                source_sequence: None,
                body: Body::PeriodDefinition {
                    start: at(start),
                    end: at(start + length),
                    kind: if fiscal {
                        PeriodKind::Fiscal
                    } else {
                        PeriodKind::Custom
                    },
                },
            })
            .collect()
    })
}

fn run(method: Method, facts: Vec<Fact>) -> ComputeResult {
    compute(&request(method, facts)).expect("generated input is valid")
}

fn method() -> impl Strategy<Value = Method> {
    prop::sample::select(METHODS.to_vec())
}

fn automatic() -> impl Strategy<Value = Method> {
    prop::sample::select(AUTOMATIC.to_vec())
}

fn select(i: usize, spend: &str, entries: &[(AssetId, String, Decimal)]) -> Fact {
    let mut f = fact(
        i,
        "s",
        Body::LotSelect {
            spend: id(spend.to_owned()),
            selections: entries
                .iter()
                .map(|(asset, origin, qty)| Selected {
                    asset: asset.clone(),
                    origin: id(origin.clone()),
                    qty: qty.clone(),
                })
                .collect(),
        },
    );
    // Just before or just after the spend, so cuts fall between them.
    let seconds = if i.is_multiple_of(2) {
        i * 10 + 5
    } else {
        i * 10 - 5
    };
    f.occurred_at = at(seconds);
    f
}

/// Selections that make Spec ID take exactly what FIFO takes, for histories of funds, buys and
/// sells (in order, so oldest is first-created). Lots are tracked per account as a FIFO queue
/// of (origin, units left).
fn fifo_selections(ops: &[Op]) -> Vec<Fact> {
    let mut lots: BTreeMap<usize, Vec<(String, u64)>> = BTreeMap::new();
    let mut out = Vec::new();
    for (i, op) in ops.iter().enumerate() {
        match *op {
            Op::Buy { acct, units, .. } => lots
                .entry(acct)
                .or_default()
                .push((format!("f{i:03}"), units)),
            Op::Sell { acct, units, .. } => {
                let queue = lots.entry(acct).or_default();
                let mut left = units;
                let mut entries = Vec::new();
                for (origin, open) in queue.iter_mut() {
                    if left == 0 {
                        break;
                    }
                    let take = left.min(*open);
                    if take > 0 {
                        entries.push((xyz(), origin.clone(), whole(take)));
                        *open -= take;
                        left -= take;
                    }
                }
                if !entries.is_empty() {
                    // Reversed: the order of entries must not matter (§8.2).
                    entries.reverse();
                    out.push(select(i, &format!("f{i:03}"), &entries));
                }
            }
            _ => {}
        }
    }
    out
}

/// Selections for every reporting-currency spend (each buy), taking from the funding lots in an
/// order chosen by `seed` rather than FIFO's.
fn usd_selections(ops: &[Op], seed: u64) -> Vec<Fact> {
    let mut lots: BTreeMap<usize, Vec<(String, u64)>> = BTreeMap::new();
    let mut state = seed | 1;
    let mut out = Vec::new();
    for (i, op) in ops.iter().enumerate() {
        match *op {
            Op::Fund { acct, cents } => lots
                .entry(acct)
                .or_default()
                .push((format!("f{i:03}"), cents)),
            Op::Buy {
                acct,
                units,
                cents_each,
            } => {
                let queue = lots.entry(acct).or_default();
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                let turn = (state % queue.len().max(1) as u64) as usize;
                queue.rotate_left(turn);
                let mut left = units * cents_each;
                let mut entries = Vec::new();
                for (origin, open) in queue.iter_mut() {
                    let take = left.min(*open);
                    if take > 0 {
                        entries.push((usd(), origin.clone(), cents(take)));
                        *open -= take;
                        left -= take;
                    }
                }
                out.push(select(i, &format!("f{i:03}"), &entries));
            }
            _ => {}
        }
    }
    out
}

/// Each scope's balance by a plain fold: arrivals add, spends take what's there (a shortfall
/// leaves zero). Valid because generated facts are already in order.
fn balances(ops: &[Op]) -> BTreeMap<Scope, i128> {
    let mut b: BTreeMap<Scope, i128> = BTreeMap::new();
    let scope = |acct, asset| Scope {
        account: account(acct),
        asset,
    };
    let mut add = |s: Scope, q: i128| {
        let v = b.entry(s).or_default();
        *v = (*v + q).max(0);
    };
    for op in ops {
        match *op {
            Op::Fund { acct, cents } => add(scope(acct, usd()), cents as i128),
            Op::Buy {
                acct,
                units,
                cents_each,
            } => {
                add(scope(acct, usd()), -((units * cents_each) as i128));
                add(scope(acct, xyz()), units as i128);
            }
            Op::Sell {
                acct,
                units,
                cents_each,
            } => {
                add(scope(acct, xyz()), -(units as i128));
                add(scope(acct, usd()), (units * cents_each) as i128);
            }
            Op::Move {
                from, units, lost, ..
            } => {
                add(scope(from, xyz()), -(units as i128));
                add(scope(1 - from, xyz()), (units - lost) as i128);
            }
            Op::Gift { acct, units } => add(scope(acct, xyz()), units as i128),
            Op::Withdraw { acct, units } => add(scope(acct, xyz()), -(units as i128)),
        }
    }
    b
}

/// Makes a history spend only what's there: every spend is cut to the balance, and dropped when
/// nothing is left. No shortfalls, so every cost stays known.
fn feasible(ops: Vec<Op>) -> Vec<Op> {
    let mut b: BTreeMap<(usize, bool), u64> = BTreeMap::new(); // (account, is_usd)
    let mut out = Vec::new();
    for op in ops {
        let op = match op {
            Op::Fund { acct, cents } => {
                *b.entry((acct, true)).or_default() += cents;
                Some(op)
            }
            Op::Buy {
                acct,
                units,
                cents_each,
            } => {
                let cash = b.get(&(acct, true)).copied().unwrap_or(0);
                let units = units.min(cash / cents_each);
                (units > 0).then(|| {
                    *b.entry((acct, true)).or_default() -= units * cents_each;
                    *b.entry((acct, false)).or_default() += units;
                    Op::Buy {
                        acct,
                        units,
                        cents_each,
                    }
                })
            }
            Op::Sell {
                acct,
                units,
                cents_each,
            } => {
                let units = units.min(b.get(&(acct, false)).copied().unwrap_or(0));
                (units > 0).then(|| {
                    *b.entry((acct, false)).or_default() -= units;
                    *b.entry((acct, true)).or_default() += units * cents_each;
                    Op::Sell {
                        acct,
                        units,
                        cents_each,
                    }
                })
            }
            Op::Move {
                from,
                units,
                lost,
                delay,
            } => {
                let units = units.min(b.get(&(from, false)).copied().unwrap_or(0));
                (units > 0).then(|| {
                    let lost = lost.min(units - 1);
                    *b.entry((from, false)).or_default() -= units;
                    *b.entry((1 - from, false)).or_default() += units - lost;
                    Op::Move {
                        from,
                        units,
                        lost,
                        delay,
                    }
                })
            }
            Op::Gift { .. } | Op::Withdraw { .. } => None,
        };
        out.extend(op);
    }
    out
}

/// Computes `facts` in pieces: up to each cut in turn, each piece resuming from the last one's
/// checkpoint, then the rest. With `minimal`, a resume gets only `facts_to_resume`.
fn in_pieces(method: Method, facts: &[Fact], cuts: &[Timestamp], minimal: bool) -> ComputeResult {
    let mut checkpoint = None;
    let mut realizations = Vec::new();
    let mut diagnostics = Vec::new();
    let mut ends: Vec<Option<Timestamp>> = cuts.iter().cloned().map(Some).collect();
    ends.push(None);
    let mut last = None;
    for as_of in ends {
        let given: Vec<Fact> = match (&checkpoint, minimal) {
            (Some(Checkpoint { cut: Some(cut), .. }), true) => {
                facts_to_resume(facts, cut).into_iter().cloned().collect()
            }
            _ => facts.to_vec(),
        };
        let mut req = request(method, given);
        req.as_of = as_of;
        req.checkpoint = checkpoint.take();
        let piece = compute(&req).expect("resumable");
        realizations.extend(piece.realizations.iter().cloned());
        diagnostics.extend(piece.diagnostics.iter().cloned());
        checkpoint = Some(piece.checkpoint.clone());
        last = Some(piece);
    }
    let last = last.expect("at least one piece");
    ComputeResult {
        realizations,
        open: last.open,
        diagnostics,
        checkpoint: last.checkpoint,
    }
}

fn cuts(ops: &[Op], picks: &[prop::sample::Index]) -> Vec<Timestamp> {
    // Any second, not only fact times: a cut can fall between a transfer's in and its out.
    let mut cuts: Vec<Timestamp> = picks.iter().map(|p| at(p.index(ops.len() * 10))).collect();
    cuts.sort();
    cuts.dedup();
    cuts
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn input_order_doesnt_matter(
        ops in history(None, true, true),
        method in method(),
        seed in any::<u64>(),
    ) {
        let ordered = facts(&ops);
        let mut shuffled = ordered.clone();
        // A deterministic shuffle from the seed.
        let mut state = seed | 1;
        for i in (1..shuffled.len()).rev() {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            shuffled.swap(i, (state % (i as u64 + 1)) as usize);
        }
        prop_assert_eq!(run(method, ordered), run(method, shuffled));
    }

    #[test]
    fn reporting_currency_gain_is_exactly_zero(ops in history(None, true, true), method in method()) {
        for r in run(method, facts(&ops)).realizations {
            if r.scope.asset == usd() {
                prop_assert_eq!(r.gain, Some(BigInt::from(0)));
                prop_assert_eq!(r.proceeds.map(|p| p.exact), r.basis.map(|b| b.exact));
            }
        }
    }

    #[test]
    fn open_quantity_is_conserved(ops in history(None, true, true), method in method()) {
        let result = run(method, facts(&ops));
        let blocked: Vec<&Scope> = result
            .diagnostics
            .iter()
            .filter(|d| d.kind.blocks())
            .filter_map(|d| d.scope.as_ref())
            .collect();
        let mut open: BTreeMap<Scope, i128> = BTreeMap::new();
        for o in &result.open {
            *open.entry(o.scope.clone()).or_default() += i128::try_from(&o.qty).unwrap();
        }
        for (scope, expected) in balances(&ops) {
            if blocked.contains(&&scope) {
                continue;
            }
            let actual = open.get(&scope).copied().unwrap_or(0);
            prop_assert_eq!(actual, expected, "{:?}", scope);
        }
    }

    /// With every cost known and nothing leaving tracking, cost is neither created nor lost:
    /// what's open plus what was realized equals what came in.
    #[test]
    fn cost_is_conserved(ops in history(None, false, true), method in automatic()) {
        let ops = feasible(ops);
        let result = run(method, facts(&ops));
        prop_assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
        let mut came_in = BigRational::from_integer(0.into());
        for op in &ops {
            let c = match *op {
                Op::Fund { cents, .. } => cents,
                Op::Buy { units, cents_each, .. } | Op::Sell { units, cents_each, .. } => {
                    units * cents_each
                }
                _ => 0,
            };
            came_in += BigRational::new(c.into(), 100.into());
        }
        let open: BigRational = result.open.iter().map(|o| o.cost.clone().unwrap().exact).sum();
        let realized: BigRational =
            result.realizations.iter().map(|r| r.basis.clone().unwrap().exact).sum();
        prop_assert_eq!(open + realized, came_in);
    }

    /// When every intake has the same unit cost, the method can't matter (§22).
    #[test]
    fn methods_agree_at_one_unit_cost(ops in history(Some(1234), false, false)) {
        // Feasible, so no shortfall brings an unknown cost that would block HIFO.
        let ops = feasible(ops);
        let bases = |method| {
            run(method, facts(&ops))
                .realizations
                .into_iter()
                .map(|r| (r.event, r.qty, r.basis.map(|b| b.exact)))
                .collect::<Vec<_>>()
        };
        let fifo = bases(Method::Fifo);
        for method in [Method::Lifo, Method::Hifo, Method::Avg] {
            prop_assert_eq!(&fifo, &bases(method), "{:?}", method);
        }
    }

    #[test]
    fn rounded_edges_sum_to_rounded_basis(ops in history(None, true, true), method in method()) {
        for r in run(method, facts(&ops)).realizations {
            let costs: Option<Vec<BigInt>> =
                r.edges.iter().map(|e| e.cost.as_ref().map(|c| c.rounded.clone())).collect();
            if let (Some(basis), Some(costs)) = (r.basis, costs) {
                prop_assert_eq!(costs.into_iter().sum::<BigInt>(), basis.rounded);
            }
            let qty: BigInt = r.edges.iter().map(|e| e.qty.clone()).sum();
            prop_assert_eq!(qty, r.qty);
        }
    }

    /// Spec ID with selections that name what FIFO would take gives FIFO's result exactly, IDs
    /// included: selections reach the right nodes, and their entries' order doesn't matter.
    #[test]
    fn spec_id_choosing_fifo_is_fifo(ops in history(None, false, false)) {
        let ops: Vec<Op> = feasible(ops.into_iter().filter(|o| matches!(o, Op::Fund { .. } | Op::Buy { .. } | Op::Sell { .. })).collect());
        let mut with = facts(&ops);
        with.extend(fifo_selections(&ops));
        let spec = run(Method::SpecId, with);
        prop_assert!(spec.diagnostics.is_empty(), "{:?}", spec.diagnostics);
        // The checkpoints differ (book, and the selections' fold positions); the outputs don't.
        let fifo = run(Method::Fifo, facts(&ops));
        prop_assert_eq!(
            (spec.realizations, spec.open, spec.diagnostics),
            (fifo.realizations, fifo.open, fifo.diagnostics)
        );
    }

    /// The reporting currency's lots can be chosen in any order without changing any value
    /// (the reason it may default to FIFO in Spec ID books).
    #[test]
    fn reporting_currency_choice_changes_no_value(ops in history(None, false, false), seed in any::<u64>()) {
        let ops: Vec<Op> = feasible(ops.into_iter().filter(|o| matches!(o, Op::Fund { .. } | Op::Buy { .. })).collect());
        let values = |r: ComputeResult| {
            let realized: Vec<_> = r
                .realizations
                .into_iter()
                .map(|x| (x.event, x.qty, x.proceeds, x.basis, x.gain))
                .collect();
            let mut open: BTreeMap<Scope, (BigInt, BigRational)> = BTreeMap::new();
            for o in r.open {
                let e = open.entry(o.scope).or_insert((BigInt::from(0), BigRational::from_integer(0.into())));
                e.0 += o.qty;
                e.1 += o.cost.unwrap().exact;
            }
            (realized, open, r.diagnostics)
        };
        let mut with = facts(&ops);
        with.extend(usd_selections(&ops, seed));
        let chosen = run(Method::SpecId, with);
        prop_assert!(chosen.diagnostics.is_empty(), "{:?}", chosen.diagnostics);
        prop_assert_eq!(values(chosen), values(run(Method::SpecId, facts(&ops))));
    }

    /// Periods change no holding (§13): with any periods added, realizations, open nodes and every
    /// other diagnostic are the same; and resuming with them still equals the full computation.
    #[test]
    fn periods_change_no_holding(
        (ops, periods) in history(None, true, true)
            .prop_flat_map(|ops| { let n = ops.len(); (Just(ops), periods(n)) }),
        method in method(),
        picks in prop::collection::vec(any::<prop::sample::Index>(), 1..4),
        minimal in any::<bool>(),
    ) {
        let without = run(method, facts(&ops));
        let mut all = facts(&ops);
        all.extend(periods.iter().cloned());
        let with = run(method, all.clone());
        let others: Vec<_> = with
            .diagnostics
            .iter()
            .filter(|d| d.kind != DiagnosticKind::OverlappingPeriods)
            .cloned()
            .collect();
        prop_assert_eq!(&with.realizations, &without.realizations);
        prop_assert_eq!(&with.open, &without.open);
        prop_assert_eq!(others, without.diagnostics);
        prop_assert_eq!(in_pieces(method, &all, &cuts(&ops, &picks), minimal), with);
    }

    /// Resuming equals computing from zero (§14.5): for every method, history and cut, the pieces
    /// give the same realizations, diagnostics, open nodes and final checkpoint, IDs included.
    #[test]
    fn resume_equals_full(
        ops in history(None, true, true),
        method in method(),
        picks in prop::collection::vec(any::<prop::sample::Index>(), 1..4),
        minimal in any::<bool>(),
    ) {
        let all = facts(&ops);
        let full = run(method, all.clone());
        prop_assert_eq!(in_pieces(method, &all, &cuts(&ops, &picks), minimal), full);
    }

    /// The same with Spec ID selections, which are read before the fold and may sit on either
    /// side of a cut.
    #[test]
    fn resume_equals_full_with_selections(
        ops in history(None, false, false),
        picks in prop::collection::vec(any::<prop::sample::Index>(), 1..4),
        minimal in any::<bool>(),
    ) {
        let ops = feasible(
            ops.into_iter()
                .filter(|o| matches!(o, Op::Fund { .. } | Op::Buy { .. } | Op::Sell { .. }))
                .collect(),
        );
        prop_assume!(!ops.is_empty());
        let mut all = facts(&ops);
        all.extend(fifo_selections(&ops));
        let full = run(Method::SpecId, all.clone());
        prop_assert_eq!(in_pieces(Method::SpecId, &all, &cuts(&ops, &picks), minimal), full);
    }

    /// HIFO blocks only after something made a non-reporting cost unknown.
    #[test]
    fn hifo_blocks_only_after_an_unknown_cost(ops in history(None, true, true)) {
        let result = run(Method::Hifo, facts(&ops));
        let first_block = result
            .diagnostics
            .iter()
            .position(|d| d.kind == DiagnosticKind::HifoUnknownBasis);
        if let Some(at) = first_block {
            let cause = result.diagnostics[..at].iter().any(|d| {
                matches!(d.kind, DiagnosticKind::UnknownBasis | DiagnosticKind::Shortfall)
                    && d.scope.as_ref().is_some_and(|s| s.asset == xyz())
            });
            prop_assert!(cause, "{:?}", result.diagnostics);
        }
    }
}

#[test]
fn a_wrap_into_the_same_asset_is_refused() {
    let wrap = Fact {
        id: id("w".into()),
        occurred_at: at(0),
        source: "test".into(),
        source_sequence: None,
        body: Body::Exchange(Exchange {
            account: account(0),
            give: Amount {
                asset: xyz(),
                qty: whole(1),
            },
            get: Amount {
                asset: xyz(),
                qty: whole(1),
            },
            fee: None,
            valuation: None,
            kind: ExchangeKind::Wrap,
        }),
    };
    let refused = compute(&request(Method::Fifo, vec![wrap])).unwrap_err();
    assert_eq!(refused.len(), 1);
}

#[test]
fn a_period_must_end_after_it_starts() {
    let period = |start, end| Fact {
        id: id(format!("p{start}-{end}")),
        occurred_at: at(0),
        source: "test".into(),
        source_sequence: None,
        body: Body::PeriodDefinition {
            start: at(start),
            end: at(end),
            kind: PeriodKind::Custom,
        },
    };
    for (start, end) in [(5, 5), (5, 4)] {
        let refused = compute(&request(Method::Fifo, vec![period(start, end)])).unwrap_err();
        assert_eq!(refused.len(), 1, "[{start}, {end})");
    }
    assert!(compute(&request(Method::Fifo, vec![period(5, 6)])).is_ok());
}
