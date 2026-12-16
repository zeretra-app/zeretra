//! Properties every book must hold (spec §22), over random histories: determinism whatever the
//! input order, a reporting-currency gain of exactly 0, quantity and cost conservation, every
//! method agreeing when all intakes share one unit cost, and rounded edges summing to the basis.

use proptest::prelude::*;
use std::collections::BTreeMap;
use zeretra_cost_basis_core::{
    AccountId, Amount, AssetId, BigInt, BigRational, Body, Book, ComputeRequest, ComputeResult,
    Decimal, DiagnosticKind, Exchange, ExchangeKind, Fact, FactId, Method, Scope, Timestamp,
    Transfer, compute,
};

const METHODS: [Method; 4] = [Method::Fifo, Method::Lifo, Method::Hifo, Method::Avg];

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
    /// XYZ moves between the accounts, linked; `lost` units are a fee on the way.
    Move { from: usize, units: u64, lost: u64 },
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
        (0usize..2, 1u64..50, if lossy { 0u64..3 } else { 0u64..1 })
            .prop_map(|(from, units, lost)| Op::Move {
                from,
                units,
                lost: lost.min(units - 1),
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
        occurred_at: at(i),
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
            Op::Move { from, units, lost } => {
                let side = |acct, units| Transfer {
                    account: account(acct),
                    asset: xyz(),
                    qty: whole(units),
                };
                out.push(fact(i, "o", Body::TransferOut(side(from, units))));
                out.push(fact(i, "i", Body::TransferIn(side(1 - from, units - lost))));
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
    }
}

fn run(method: Method, facts: Vec<Fact>) -> ComputeResult {
    compute(&request(method, facts)).expect("generated input is valid")
}

fn method() -> impl Strategy<Value = Method> {
    prop::sample::select(METHODS.to_vec())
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
            Op::Move { from, units, lost } => {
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
            Op::Move { from, units, lost } => {
                let units = units.min(b.get(&(from, false)).copied().unwrap_or(0));
                (units > 0).then(|| {
                    let lost = lost.min(units - 1);
                    *b.entry((from, false)).or_default() -= units;
                    *b.entry((1 - from, false)).or_default() += units - lost;
                    Op::Move { from, units, lost }
                })
            }
            Op::Gift { .. } | Op::Withdraw { .. } => None,
        };
        out.extend(op);
    }
    out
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
    fn cost_is_conserved(ops in history(None, false, true), method in method()) {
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
