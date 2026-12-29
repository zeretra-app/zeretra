//! Properties every book must hold (spec §22), over random histories: determinism whatever the
//! input order, a reporting-currency gain of exactly 0, quantity and cost conservation, every
//! method agreeing when all intakes share one unit cost, and rounded edges summing to the basis.

use proptest::prelude::*;
use std::collections::{BTreeMap, BTreeSet};
use zeretra_cost_basis_core::{
    AccountId, Amount, AssetId, BigInt, BigRational, Body, Book, Checkpoint, ComputeRequest,
    ComputeResult, Decimal, DiagnosticKind, Exchange, ExchangeKind, ExpenseKind, Fact, FactId,
    IncomeKind, InputError, Method, Observer, Output, PeriodKind, Scope, Selected, Timestamp,
    Transfer, facts_to_resume, verify,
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
    /// An opening balance of XYZ, with a USD basis or none, acquired `back` seconds before it
    /// holds (or when it holds).
    Open {
        acct: usize,
        units: u64,
        basis: Option<u64>,
        back: Option<usize>,
    },
    /// XYZ traded for ABC: with its own USD valuation (`valued`) or none, worth `cents_each` per
    /// unit of what's received (`by_get`) or of what's given.
    Swap {
        acct: usize,
        units: u64,
        got: u64,
        cents_each: u64,
        by_get: bool,
        valued: bool,
    },
    /// A fee of `qty` USD cents (`usd`) or XYZ units, on its own: paid as part of the previous
    /// op's event when it `joins` it, else an expense.
    Pay {
        acct: usize,
        qty: u64,
        usd: bool,
        joins: bool,
    },
    /// An expense of `qty` USD cents (`usd`) or XYZ units, of kind `EXPENSE_KINDS[kind]`.
    Spend {
        acct: usize,
        qty: u64,
        usd: bool,
        kind: usize,
    },
    /// A slash of `qty` USD cents (`usd`) or XYZ units.
    Lose { acct: usize, qty: u64, usd: bool },
    /// XYZ received as income: valued by its source at `cents_each` per unit, or not valued.
    Earn {
        acct: usize,
        units: u64,
        cents_each: Option<u64>,
    },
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
    if lossy {
        ops.push(
            (0usize..2, 1u64..5_000, any::<bool>(), 0usize..4)
                .prop_map(|(acct, qty, usd, kind)| Op::Spend {
                    acct,
                    qty: if usd { qty } else { qty % 5 + 1 },
                    usd,
                    kind,
                })
                .boxed(),
        );
        ops.push(
            (0usize..2, 1u64..5_000, any::<bool>())
                .prop_map(|(acct, qty, usd)| Op::Lose {
                    acct,
                    qty: if usd { qty } else { qty % 5 + 1 },
                    usd,
                })
                .boxed(),
        );
        ops.push(
            (
                0usize..2,
                1u64..5_000,
                any::<bool>(),
                prop::bool::weighted(0.8),
            )
                .prop_map(|(acct, qty, usd, joins)| Op::Pay {
                    acct,
                    qty: if usd { qty } else { qty % 5 + 1 },
                    usd,
                    joins,
                })
                .boxed(),
        );
    }
    if gifts {
        ops.push(
            (0usize..2, 1u64..50, prop::option::of(1u64..50_000))
                .prop_map(|(acct, units, cents_each)| Op::Earn {
                    acct,
                    units,
                    cents_each,
                })
                .boxed(),
        );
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
        ops.push(
            (
                0usize..2,
                1u64..50,
                prop::option::of(0u64..1_000_000),
                prop::option::of(0usize..400),
            )
                .prop_map(|(acct, units, basis, back)| Op::Open {
                    acct,
                    units,
                    basis,
                    back,
                })
                .boxed(),
        );
        ops.push(
            (
                0usize..2,
                1u64..50,
                1u64..50,
                1u64..50_000,
                any::<bool>(),
                prop::bool::weighted(0.75),
            )
                .prop_map(|(acct, units, got, cents_each, by_get, valued)| Op::Swap {
                    acct,
                    units,
                    got,
                    cents_each,
                    by_get,
                    valued,
                })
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

const EXPENSE_KINDS: [ExpenseKind; 4] = [
    ExpenseKind::Funding,
    ExpenseKind::Interest,
    ExpenseKind::FuturesPnl,
    ExpenseKind::Other,
];

/// USD cents or XYZ units paid.
fn paid(usd: bool, qty: u64) -> (AssetId, Decimal) {
    if usd {
        (usd_asset(), cents(qty))
    } else {
        (xyz(), whole(qty))
    }
}

/// `usd()`, where a binding named `usd` shadows it.
fn usd_asset() -> AssetId {
    usd()
}

fn xyz() -> AssetId {
    AssetId::new("XYZ").unwrap()
}

fn abc() -> AssetId {
    AssetId::new("ABC").unwrap()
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

/// Cents as a value: zero allowed.
fn value_cents(c: u64) -> Decimal {
    Decimal::parse_value(&format!("{}.{:02}", c / 100, c % 100)).unwrap()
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
            Op::Open {
                acct,
                units,
                basis,
                back,
            } => out.push(fact(
                i,
                "",
                Body::OpeningBalance {
                    account: account(acct),
                    asset: xyz(),
                    qty: whole(units),
                    basis: basis.map(|c| amount(usd(), value_cents(c))),
                    acquired_at: back.map(|b| at((i * 10).saturating_sub(b))),
                },
            )),
            Op::Swap {
                acct,
                units,
                got,
                cents_each,
                by_get,
                valued,
            } => {
                let mut swap = trade(acct, amount(xyz(), whole(units)), amount(abc(), whole(got)));
                if let (Body::Exchange(x), true) = (&mut swap, valued) {
                    let priced = if by_get { got } else { units };
                    x.valuation = Some(amount(usd(), cents(priced * cents_each)));
                }
                out.push(fact(i, "", swap));
            }
            Op::Pay {
                acct,
                qty,
                usd,
                joins,
            } => {
                let (asset, qty) = if usd {
                    (usd_asset(), cents(qty))
                } else {
                    (xyz(), whole(qty))
                };
                let for_event = (joins && i > 0).then(|| match ops[i - 1] {
                    Op::Move { .. } => id(format!("f{:03}o", i - 1)),
                    _ => id(format!("f{:03}", i - 1)),
                });
                out.push(fact(
                    i,
                    "",
                    Body::Fee {
                        account: account(acct),
                        asset,
                        qty,
                        for_event,
                    },
                ));
            }
            Op::Spend {
                acct,
                qty,
                usd,
                kind,
            } => {
                let (asset, qty) = paid(usd, qty);
                out.push(fact(
                    i,
                    "",
                    Body::Expense {
                        account: account(acct),
                        asset,
                        qty,
                        kind: EXPENSE_KINDS[kind],
                    },
                ));
            }
            Op::Lose { acct, qty, usd } => {
                let (asset, qty) = paid(usd, qty);
                out.push(fact(
                    i,
                    "",
                    Body::Slash {
                        account: account(acct),
                        asset,
                        qty,
                    },
                ));
            }
            Op::Earn {
                acct,
                units,
                cents_each,
            } => out.push(fact(
                i,
                "",
                Body::Income {
                    account: account(acct),
                    asset: xyz(),
                    qty: whole(units),
                    kind: IncomeKind::Staking,
                    accrued_at: None,
                    valuation: cents_each.map(|c| amount(usd(), cents(units * c))),
                },
            )),
        }
    }
    out
}

/// Every asset's info (§5): USD at 2 decimals, XYZ and ABC in whole units.
fn infos() -> Vec<Fact> {
    [(usd(), 2), (xyz(), 0), (abc(), 0)]
        .into_iter()
        .map(|(asset, scale)| Fact {
            id: id(format!("asset-{asset}")),
            occurred_at: at(0),
            source: "test".into(),
            source_sequence: None,
            body: Body::AssetInfo {
                asset,
                scale,
                attributes: BTreeMap::new(),
            },
        })
        .collect()
}

/// `recorded`, with every asset's info recorded first, when anything is.
fn with_infos(mut recorded: BTreeMap<FactId, Timestamp>) -> BTreeMap<FactId, Timestamp> {
    if !recorded.is_empty() {
        recorded.extend(infos().into_iter().map(|f| (f.id, at(0))));
    }
    recorded
}

/// A request for `facts`, with every asset's info added unless they give one of those.
fn request(method: Method, mut facts: Vec<Fact>) -> ComputeRequest {
    let defaults = infos();
    if !facts.iter().any(|f| defaults.iter().any(|i| i.id == f.id)) {
        facts.extend(defaults);
    }
    ComputeRequest {
        book: Book {
            method,
            reporting_currency: usd(),
            regime: "neutral".into(),
        },
        facts,
        as_of: None,
        checkpoint: None,
        recorded_at: BTreeMap::new(),
        known_as_of: None,
        output: Output::Full,
    }
}

/// The engine, with every graph computed from zero checked against the rules it's built by
/// (§7.2): every property checks them, on every history it generates.
fn compute(request: &ComputeRequest) -> Result<ComputeResult, Vec<InputError>> {
    let result = zeretra_cost_basis_core::compute(request)?;
    if request.checkpoint.is_none() {
        checked(&result);
    }
    Ok(result)
}

fn checked(result: &ComputeResult) {
    if result.graph.is_some()
        && let Err(problems) = verify(result)
    {
        panic!("the graph breaks its rules:\n{}", problems.join("\n"));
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

/// Method elections, each from its own one-second fiscal period starting at a chosen second (so
/// periods never overlap), for a random target, written at a random second: before or after its
/// period starts, and on either side of a cut, since an election takes effect at its period's
/// start, not when it was written. One per target and start.
fn elections(ops: usize, methods: &'static [Method]) -> impl Strategy<Value = Vec<Fact>> {
    let span = ops * 10 + 10;
    let one = (
        0..span,
        0..span,
        prop::option::of(0usize..2),
        prop::option::of(any::<bool>()),
        prop::sample::select(methods),
    );
    prop::collection::vec(one, 0..5).prop_map(move |picked| {
        let mut out = Vec::new();
        let mut periods = BTreeSet::new();
        let mut targets = BTreeSet::new();
        for (n, (start, written, acct, usd_asset, method)) in picked.into_iter().enumerate() {
            if !targets.insert((acct, usd_asset, start)) {
                continue;
            }
            let period = id(format!("p@{start}"));
            if periods.insert(start) {
                out.push(Fact {
                    id: period.clone(),
                    occurred_at: at(span),
                    source: "test".into(),
                    source_sequence: None,
                    body: Body::PeriodDefinition {
                        start: at(start),
                        end: at(start + 1),
                        kind: PeriodKind::Fiscal,
                    },
                });
            }
            out.push(election(n, acct, usd_asset, method, period, at(written)));
        }
        out
    })
}

fn election(
    n: usize,
    acct: Option<usize>,
    usd_asset: Option<bool>,
    method: Method,
    from_period: FactId,
    written: Timestamp,
) -> Fact {
    Fact {
        id: id(format!("e{n}")),
        occurred_at: written,
        source: "test".into(),
        source_sequence: None,
        body: Body::MethodElection {
            account: acct.map(account),
            asset: usd_asset.map(|u| if u { usd() } else { xyz() }),
            method,
            from_period,
        },
    }
}

/// Retraction chains (§3.4): each pick withdraws a fact by a chain of 1 to 3 retractions, each
/// naming the one before (so an even chain brings the fact back), written at a random second.
/// Periods aren't picked: withdrawing one makes its elections inert, which removing it wouldn't.
/// Returns the retractions and the facts they withdraw: those with an odd chain.
fn retractions(
    facts: &[Fact],
    picks: &[(prop::sample::Index, usize, usize)],
) -> (Vec<Fact>, BTreeSet<FactId>) {
    let candidates: Vec<&Fact> = facts
        .iter()
        .filter(|f| !matches!(f.body, Body::PeriodDefinition { .. }))
        .collect();
    let mut out = Vec::new();
    let mut withdrawn = BTreeSet::new();
    if candidates.is_empty() {
        return (out, withdrawn);
    }
    for (n, (pick, depth, written)) in picks.iter().enumerate() {
        let target = &candidates[pick.index(candidates.len())].id;
        let mut named = target.clone();
        for k in 0..*depth {
            let r = retract(&format!("r{n}.{k}"), &named, at(*written));
            named = r.id.clone();
            out.push(r);
        }
        if depth % 2 == 1 {
            withdrawn.insert(target.clone());
        }
    }
    (out, withdrawn)
}

fn retract(name: &str, target: &FactId, written: Timestamp) -> Fact {
    Fact {
        id: id(name.into()),
        occurred_at: written,
        source: "test".into(),
        source_sequence: None,
        body: Body::Retract {
            fact: target.clone(),
            reason: "test".into(),
        },
    }
}

/// Basis declarations for any transfer in or opening balance, valid or not (a linked in, an
/// opening balance with a basis, a date after the intake, two for one intake), written at any
/// second.
fn declarations(
    facts: &[Fact],
    picks: &[(prop::sample::Index, u64, Option<usize>, usize)],
) -> Vec<Fact> {
    let intakes: Vec<&Fact> = facts
        .iter()
        .filter(|f| matches!(f.body, Body::TransferIn(_) | Body::OpeningBalance { .. }))
        .collect();
    if intakes.is_empty() {
        return Vec::new();
    }
    picks
        .iter()
        .enumerate()
        .map(|(n, (pick, cost, at_second, written))| {
            declaration(
                &format!("d{n}"),
                &intakes[pick.index(intakes.len())].id,
                *cost,
                at_second.map(at),
                at(*written),
            )
        })
        .collect()
}

fn declaration(
    name: &str,
    intake: &FactId,
    cost: u64,
    acquired_at: Option<Timestamp>,
    written: Timestamp,
) -> Fact {
    Fact {
        id: id(name.into()),
        occurred_at: written,
        source: "test".into(),
        source_sequence: None,
        body: Body::BasisDeclaration {
            intake: intake.clone(),
            cost: Amount {
                asset: usd(),
                qty: value_cents(cost),
            },
            acquired_at,
        },
    }
}

const OBSERVERS: [Observer; 3] = [Observer::User, Observer::Exchange, Observer::Oracle];

/// One whole unit of `asset` is worth `price` of `quote`, observed for `event` (or none).
fn observation(
    name: &str,
    asset: AssetId,
    quote: AssetId,
    price: Decimal,
    observer: Observer,
    event: Option<&FactId>,
    written: Timestamp,
) -> Fact {
    Fact {
        id: id(name.into()),
        occurred_at: written,
        source: "test".into(),
        source_sequence: None,
        body: Body::PriceObservation {
            asset,
            quote,
            price,
            observer,
            for_event: event.cloned(),
        },
    }
}

/// Prices in cents whose inverse terminates, with that inverse: 1 USD in units of the asset.
const INVERTIBLE: [(u64, &str); 12] = [
    (1, "100"),
    (2, "50"),
    (4, "25"),
    (5, "20"),
    (8, "12.5"),
    (16, "6.25"),
    (25, "4"),
    (40, "2.5"),
    (125, "0.8"),
    (400, "0.25"),
    (1000, "0.1"),
    (3125, "0.032"),
];

/// Price observations of any pair of the three assets, by any observer, for any fact of the
/// history (or a fact that isn't there, or none), written at any second. Half of them (`swap`)
/// price a swap's side in USD, either way, so that most histories have values decided by them.
fn observations(
    facts: &[Fact],
    picks: &[(prop::sample::Index, bool, u8, u64, usize, usize)],
) -> Vec<Fact> {
    let assets = [usd(), xyz(), abc()];
    let swaps: Vec<&Fact> = facts
        .iter()
        .filter(|f| matches!(&f.body, Body::Exchange(x) if x.get.asset == abc()))
        .collect();
    picks
        .iter()
        .enumerate()
        .map(|(n, (target, swap, pair, price, observer, written))| {
            let missing = id("nope".into());
            let (a, q, event) = if *swap && !swaps.is_empty() {
                // USD with XYZ or ABC, either way round.
                let (a, q) = [(1, 0), (2, 0), (0, 1), (0, 2)][*pair as usize % 4];
                (a, q, Some(&swaps[target.index(swaps.len())].id))
            } else {
                let pair = *pair as usize % 6;
                let event = match target.index(facts.len() + 2) {
                    i if i < facts.len() => Some(&facts[i].id),
                    i if i == facts.len() => Some(&missing),
                    _ => None,
                };
                (pair / 2, (pair / 2 + 1 + pair % 2) % 3, event)
            };
            observation(
                &format!("p{n}"),
                assets[a].clone(),
                assets[q].clone(),
                cents(*price),
                OBSERVERS[*observer % 3],
                event,
                at(*written),
            )
        })
        .collect()
}

fn picks_of_retractions(
    ops: usize,
) -> impl Strategy<Value = Vec<(prop::sample::Index, usize, usize)>> {
    prop::collection::vec(
        (any::<prop::sample::Index>(), 1usize..4, 0..ops * 10 + 10),
        0..5,
    )
}

/// Half a second after second `i`: no generated fact falls there.
fn half_after(i: usize) -> Timestamp {
    Timestamp::parse(&at(i).as_str().replace(".000000Z", ".500000Z")).unwrap()
}

/// What a checkpoint holds per scope, origin by origin: quantity, and the scope's total cost.
type Holdings = (
    BTreeMap<(Scope, String), BigInt>,
    BTreeMap<Scope, Option<BigRational>>,
);

fn holdings(c: &Checkpoint) -> Holdings {
    let mut by_origin: BTreeMap<(Scope, String), BigInt> = BTreeMap::new();
    let mut cost: BTreeMap<Scope, Option<BigRational>> = BTreeMap::new();
    let mut add_cost = |scope: &Scope, c: &Option<BigRational>| {
        let total = cost
            .entry(scope.clone())
            .or_insert_with(|| Some(BigRational::from_integer(0.into())));
        *total = match (total.take(), c) {
            (Some(t), Some(c)) => Some(t + c),
            _ => None,
        };
    };
    for l in &c.lots {
        *by_origin
            .entry((l.scope.clone(), format!("{:?}", l.id.origin)))
            .or_insert_with(|| BigInt::from(0)) += &l.qty;
        add_cost(&l.scope, &l.cost);
    }
    for p in &c.pools {
        for part in &p.parts {
            *by_origin
                .entry((p.scope.clone(), format!("{:?}", part.origin)))
                .or_insert_with(|| BigInt::from(0)) += &part.qty;
        }
        let parts: BigInt = p.parts.iter().map(|part| &part.qty).sum();
        assert_eq!(parts, p.qty, "a pool's parts are the pool");
        if !p.qty.is_zero_qty() {
            add_cost(&p.scope, &p.cost);
        }
    }
    (by_origin, cost)
}

trait ZeroQty {
    fn is_zero_qty(&self) -> bool;
}

impl ZeroQty for BigInt {
    fn is_zero_qty(&self) -> bool {
        *self == BigInt::from(0)
    }
}

fn run(method: Method, facts: Vec<Fact>) -> ComputeResult {
    compute(&request(method, facts)).expect("generated input is valid")
}

fn run_with(
    method: Method,
    facts: Vec<Fact>,
    recorded: &BTreeMap<FactId, Timestamp>,
    as_of: Option<Timestamp>,
) -> ComputeResult {
    let mut req = request(method, facts);
    req.recorded_at = with_infos(recorded.clone());
    req.as_of = as_of;
    compute(&req).expect("generated input is valid")
}

/// A history with January's books closed: the fiscal period `pc`, `[0, end)`, closed by `cc`
/// recorded at second 1000. Each fact is recorded on time (second 500) or, flagged in `late`,
/// at 2000; those flagged in `dismissed` are dismissed, recorded at 3000 (whether held or not).
/// `reopen` retracts the close at 1500.
struct Closed {
    facts: Vec<Fact>,
    recorded: BTreeMap<FactId, Timestamp>,
    /// The model's held facts: recorded late, and changing something before `end`: their own
    /// time or a named fact's (a link's sides, a joined fee's event) is before it, or, for an
    /// event, the time of a reference naming it or of what else that names (§13).
    late: BTreeSet<FactId>,
    period: Fact,
    dismissals: Vec<Fact>,
}

fn closed(base: &[Fact], end: usize, late: &[bool], dismissed: &[bool], reopen: bool) -> Closed {
    let flag = |flags: &[bool], i: usize| flags.get(i).copied().unwrap_or(false);
    let time: BTreeMap<&FactId, &Timestamp> =
        base.iter().map(|f| (&f.id, &f.occurred_at)).collect();
    // A fee reaches its event's time only when it's paid as part of it (§9.4).
    let joinable: BTreeSet<&FactId> = base
        .iter()
        .filter(|f| matches!(f.body, Body::Exchange(_) | Body::TransferOut(_)))
        .map(|f| &f.id)
        .collect();
    // An event changes what the books say at every reference naming it, and at what else that
    // names: a link's other side is left tracking without it.
    let mut named_by: BTreeMap<&FactId, Vec<&Timestamp>> = BTreeMap::new();
    for f in base {
        let refs: Vec<&FactId> = match &f.body {
            Body::TransferLink { out, into } => vec![out, into],
            Body::Fee {
                for_event: Some(e), ..
            } => vec![e],
            Body::LotSelect { spend, .. } => vec![spend],
            Body::BasisDeclaration { intake, .. } => vec![intake],
            Body::PriceObservation {
                for_event: Some(e), ..
            } => vec![e],
            _ => Vec::new(),
        };
        for &r in &refs {
            let times = named_by.entry(r).or_default();
            times.push(&f.occurred_at);
            times.extend(refs.iter().filter_map(|o| time.get(o).copied()));
        }
    }
    let is_event = |b: &Body| {
        matches!(
            b,
            Body::Exchange(_)
                | Body::TransferIn(_)
                | Body::TransferOut(_)
                | Body::OpeningBalance { .. }
                | Body::Income { .. }
                | Body::Fee { .. }
                | Body::Expense { .. }
                | Body::Slash { .. }
                | Body::Rebase { .. }
                | Body::Reorganization { .. }
                | Body::Adjustment { .. }
        )
    };
    let mut recorded = BTreeMap::new();
    let mut held = BTreeSet::new();
    let mut dismissals = Vec::new();
    for (i, f) in base.iter().enumerate() {
        let naming: Vec<&Timestamp> = if is_event(&f.body) {
            named_by.get(&f.id).cloned().unwrap_or_default()
        } else {
            Vec::new()
        };
        let named: Vec<&FactId> = match &f.body {
            Body::TransferLink { out, into } => vec![out, into],
            Body::Fee {
                for_event: Some(e), ..
            } if joinable.contains(e) => vec![e],
            _ => Vec::new(),
        };
        let reach = named
            .into_iter()
            .filter_map(|n| time.get(n).copied())
            .chain([&f.occurred_at])
            .chain(naming)
            .min()
            .expect("its own time");
        let is_late = flag(late, i);
        recorded.insert(f.id.clone(), at(if is_late { 2000 } else { 500 }));
        if is_late && reach < &at(end) {
            held.insert(f.id.clone());
        }
        if flag(dismissed, i) {
            // When it was written means nothing to the fold: what it changes is decided by
            // `recorded_at`. Dated first, it's never after a resume's cut by time alone.
            let d = Fact {
                id: id(format!("d{i:03}")),
                occurred_at: at(0),
                source: "test".into(),
                source_sequence: None,
                body: Body::Dismiss {
                    fact: f.id.clone(),
                    reason: "test".into(),
                },
            };
            recorded.insert(d.id.clone(), at(3000));
            dismissals.push(d);
        }
    }
    let period = Fact {
        id: id("pc".into()),
        occurred_at: at(0),
        source: "test".into(),
        source_sequence: None,
        body: Body::PeriodDefinition {
            start: at(0),
            end: at(end),
            kind: PeriodKind::Fiscal,
        },
    };
    let close = Fact {
        id: id("cc".into()),
        occurred_at: at(1000),
        source: "test".into(),
        source_sequence: None,
        body: Body::PeriodClose {
            period: period.id.clone(),
        },
    };
    recorded.insert(period.id.clone(), at(0));
    recorded.insert(close.id.clone(), at(1000));
    let mut facts = base.to_vec();
    facts.push(period.clone());
    facts.push(close.clone());
    facts.extend(dismissals.iter().cloned());
    if reopen {
        let r = retract("rc", &close.id, at(1500));
        recorded.insert(r.id.clone(), at(1500));
        facts.push(r);
    }
    Closed {
        facts,
        recorded,
        late: held,
        period,
        dismissals,
    }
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
    // A fee joined to a transfer is paid with its out, before the in arrives.
    let paid_with_move = |i: usize| {
        i > 0
            && matches!(ops[i], Op::Pay { joins: true, .. })
            && matches!(ops[i - 1], Op::Move { .. })
    };
    for (i, op) in ops.iter().enumerate() {
        if paid_with_move(i) {
            continue;
        }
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
                if let Some(Op::Pay { acct, qty, usd, .. }) =
                    ops.get(i + 1).filter(|_| paid_with_move(i + 1))
                {
                    let asset = if *usd { usd_asset() } else { xyz() };
                    add(scope(*acct, asset), -(*qty as i128));
                }
                add(scope(1 - from, xyz()), (units - lost) as i128);
            }
            Op::Gift { acct, units } | Op::Open { acct, units, .. } => {
                add(scope(acct, xyz()), units as i128)
            }
            Op::Withdraw { acct, units } => add(scope(acct, xyz()), -(units as i128)),
            Op::Swap {
                acct, units, got, ..
            } => {
                add(scope(acct, xyz()), -(units as i128));
                add(scope(acct, abc()), got as i128);
            }
            Op::Pay { acct, qty, usd, .. }
            | Op::Spend { acct, qty, usd, .. }
            | Op::Lose { acct, qty, usd } => {
                let asset = if usd { usd_asset() } else { xyz() };
                add(scope(acct, asset), -(qty as i128));
            }
            Op::Earn { acct, units, .. } => add(scope(acct, xyz()), units as i128),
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
            // Only what's there; never with a sale, whose fees come off the proceeds: the cost
            // of every fee kept is then in what's open, what was realized, or an expense.
            Op::Pay {
                acct,
                qty,
                usd,
                joins,
            } => {
                let joins = joins && !matches!(out.last(), Some(Op::Sell { .. }));
                // A fee joined to a transfer is paid with its out, before the in arrives.
                let arriving = match out.last() {
                    Some(&Op::Move {
                        from, units, lost, ..
                    }) if joins && !usd && acct == 1 - from => units - lost,
                    _ => 0,
                };
                let have = b.entry((acct, usd)).or_default();
                let qty = qty.min(have.saturating_sub(arriving));
                (qty > 0).then(|| {
                    *have -= qty;
                    Op::Pay {
                        acct,
                        qty,
                        usd,
                        joins,
                    }
                })
            }
            Op::Spend {
                acct,
                qty,
                usd,
                kind,
            } => {
                let have = b.entry((acct, usd)).or_default();
                let qty = qty.min(*have);
                (qty > 0).then(|| {
                    *have -= qty;
                    Op::Spend {
                        acct,
                        qty,
                        usd,
                        kind,
                    }
                })
            }
            Op::Lose { acct, qty, usd } => {
                let have = b.entry((acct, usd)).or_default();
                let qty = qty.min(*have);
                (qty > 0).then(|| {
                    *have -= qty;
                    Op::Lose { acct, qty, usd }
                })
            }
            Op::Gift { .. }
            | Op::Withdraw { .. }
            | Op::Open { .. }
            | Op::Swap { .. }
            | Op::Earn { .. } => None,
        };
        out.extend(op);
    }
    out
}

/// Computes `facts` in pieces: up to each cut in turn, each piece resuming from the last one's
/// checkpoint, then the rest. With `minimal`, a resume gets only `facts_to_resume`.
fn in_pieces(method: Method, facts: &[Fact], cuts: &[Timestamp], minimal: bool) -> ComputeResult {
    in_pieces_with(method, facts, &BTreeMap::new(), cuts, minimal)
}

fn in_pieces_with(
    method: Method,
    facts: &[Fact],
    recorded: &BTreeMap<FactId, Timestamp>,
    cuts: &[Timestamp],
    minimal: bool,
) -> ComputeResult {
    in_pieces_known(method, facts, recorded, cuts, minimal, None)
}

/// `in_pieces_with`, every piece as known at `known` (§13).
fn in_pieces_known(
    method: Method,
    facts: &[Fact],
    recorded: &BTreeMap<FactId, Timestamp>,
    cuts: &[Timestamp],
    minimal: bool,
    known: Option<Timestamp>,
) -> ComputeResult {
    let mut checkpoint = None;
    let mut realizations = Vec::new();
    let mut income = Vec::new();
    let mut expenses = Vec::new();
    let mut reconciliation = Vec::new();
    let mut diagnostics = Vec::new();
    let mut graph = zeretra_cost_basis_core::Graph::default();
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
        req.recorded_at = with_infos(recorded.clone());
        req.known_as_of = known.clone();
        let piece = compute(&req).expect("resumable");
        realizations.extend(piece.realizations.iter().cloned());
        income.extend(piece.income.iter().cloned());
        expenses.extend(piece.expenses.iter().cloned());
        reconciliation.extend(piece.reconciliation.iter().cloned());
        diagnostics.extend(piece.diagnostics.iter().cloned());
        let part = piece.graph.clone().expect("a full output");
        graph.nodes.extend(part.nodes);
        graph.flows.extend(part.flows);
        graph.restated.extend(part.restated);
        checkpoint = Some(piece.checkpoint.clone());
        last = Some(piece);
    }
    let last = last.expect("at least one piece");
    let whole = ComputeResult {
        realizations,
        income,
        expenses,
        open: last.open,
        reconciliation,
        diagnostics,
        filing: last.filing,
        scales: last.scales,
        aliases: last.aliases,
        graph: Some(graph),
        checkpoint: last.checkpoint,
    };
    // The pieces' graphs, appended, keep the rules too.
    checked(&whole);
    whole
}

fn cuts(ops: &[Op], picks: &[prop::sample::Index]) -> Vec<Timestamp> {
    // Any second, not only fact times: a cut can fall between a transfer's in and its out.
    let mut cuts: Vec<Timestamp> = picks.iter().map(|p| at(p.index(ops.len() * 10))).collect();
    cuts.sort();
    cuts.dedup();
    cuts
}

/// A one-second fiscal period from `start`, named `name`.
fn second(name: &str, start: Timestamp, end: Timestamp) -> Fact {
    Fact {
        id: id(name.into()),
        occurred_at: at(0),
        source: "test".into(),
        source_sequence: None,
        body: Body::PeriodDefinition {
            start,
            end,
            kind: PeriodKind::Fiscal,
        },
    }
}

fn switch_to(name: &str, to: AssetId, from_period: &str, written: Timestamp) -> Fact {
    Fact {
        id: id(name.into()),
        occurred_at: written,
        source: "test".into(),
        source_sequence: None,
        body: Body::ReportingCurrency {
            currency: to,
            from_period: id(from_period.into()),
        },
    }
}

/// One whole unit of `old` in `new` for the switch `event`: `INVERTIBLE[pick]`, observed either
/// way round. Returns the observation and the rate.
fn rate(
    name: &str,
    old: &AssetId,
    new: &AssetId,
    pick: usize,
    inverted: bool,
    event: &FactId,
) -> (Fact, BigRational) {
    let (c, inverse) = INVERTIBLE[pick % INVERTIBLE.len()];
    let rate = BigRational::new(c.into(), 100.into());
    let fact = if inverted {
        let inverse = Decimal::parse(inverse).unwrap();
        observation(
            name,
            new.clone(),
            old.clone(),
            inverse,
            Observer::Oracle,
            Some(event),
            at(0),
        )
    } else {
        observation(
            name,
            old.clone(),
            new.clone(),
            cents(c),
            Observer::Oracle,
            Some(event),
            at(0),
        )
    };
    (fact, rate)
}

/// Reporting-currency switches, each from its own one-second fiscal period at a chosen start
/// (one per start), to USD, XYZ or ABC, written at a random second, with a rate observed for it
/// from each other asset (whichever is in force then), or none.
fn switches(ops: usize) -> impl Strategy<Value = Vec<Fact>> {
    let span = ops * 10 + 10;
    let one = (
        0..span,
        0..span,
        0usize..3,
        prop::option::of((0usize..12, any::<bool>())),
    );
    prop::collection::vec(one, 0..4).prop_map(move |picked| {
        let assets = [usd(), xyz(), abc()];
        let mut out = Vec::new();
        let mut starts = BTreeSet::new();
        for (n, (start, written, to, priced)) in picked.into_iter().enumerate() {
            if !starts.insert(start) {
                continue;
            }
            let period = format!("pc{start}");
            out.push(second(&period, at(start), at(start + 1)));
            let name = format!("c{n}");
            out.push(switch_to(&name, assets[to].clone(), &period, at(written)));
            if let Some((pick, inverted)) = priced {
                for (k, old) in assets.iter().enumerate().filter(|(k, _)| *k != to) {
                    let (obs, _) = rate(
                        &format!("o{n}.{k}"),
                        old,
                        &assets[to],
                        pick,
                        inverted,
                        &id(name.clone()),
                    );
                    out.push(obs);
                }
            }
        }
        out
    })
}

/// Filing elections, for this book's regime or another, of fiscal periods at chosen starts (one
/// election per period), written at a random second. Returns them with the periods this book
/// files, by start.
fn filings(ops: usize) -> impl Strategy<Value = (Vec<Fact>, Vec<FactId>)> {
    let span = ops * 10 + 10;
    prop::collection::vec((0..span, 0..span, any::<bool>()), 0..5).prop_map(move |picked| {
        let mut out = Vec::new();
        let mut filed = BTreeMap::new();
        for (n, (start, written, neutral)) in picked.into_iter().enumerate() {
            if filed.contains_key(&start) {
                continue;
            }
            let period = format!("pf{start}");
            out.push(second(&period, at(start), at(start + 1)));
            out.push(Fact {
                id: id(format!("g{n}")),
                occurred_at: at(written),
                source: "test".into(),
                source_sequence: None,
                body: Body::FilingElection {
                    regime: if neutral { "neutral" } else { "other@1" }.into(),
                    period: id(period.clone()),
                },
            });
            filed.insert(start, neutral.then(|| id(period)));
        }
        (out, filed.into_values().flatten().collect())
    })
}

/// A rebase or an adjustment of `qty` (more, or less) in `acct`.
fn changed(
    name: &str,
    written: Timestamp,
    acct: usize,
    asset: AssetId,
    qty: Decimal,
    increase: bool,
    adjustment: bool,
) -> Fact {
    let delta = zeretra_cost_basis_core::Delta { qty, increase };
    Fact {
        id: id(name.into()),
        occurred_at: written,
        source: "test".into(),
        source_sequence: None,
        body: if adjustment {
            Body::Adjustment {
                account: account(acct),
                asset,
                delta,
                reason: "test".into(),
            }
        } else {
            Body::Rebase {
                account: account(acct),
                asset,
                delta,
                evidence: zeretra_cost_basis_core::Evidence::BalanceDiff,
            }
        },
    }
}

/// The transfer no link explains that a rebase or adjustment is when it can't rescale: the same
/// ID, time and quantity.
fn as_transfer(f: &Fact) -> Fact {
    let (Body::Rebase {
        account,
        asset,
        delta,
        ..
    }
    | Body::Adjustment {
        account,
        asset,
        delta,
        ..
    }) = &f.body
    else {
        unreachable!("a rebase or an adjustment");
    };
    let t = Transfer {
        account: account.clone(),
        asset: asset.clone(),
        qty: delta.qty.clone(),
    };
    Fact {
        body: if delta.increase {
            Body::TransferIn(t)
        } else {
            Body::TransferOut(t)
        },
        ..f.clone()
    }
}

const RATIOS: [&str; 6] = ["1", "2", "0.5", "1.5", "0.25", "3"];
/// Basis fractions for XYZ, ABC and the cash: each sums to exactly 1.
const SPLITS: [[&str; 3]; 5] = [
    ["0.8", "0.15", "0.05"],
    ["1", "0", "0"],
    ["0.5", "0.5", "0"],
    ["0", "0", "1"],
    ["0.3333", "0.3333", "0.3334"],
];

/// A reorganization of XYZ into XYZ and ABC, with USD cash, by `RATIOS` and (when `known`)
/// `SPLITS`.
fn reorganize(
    name: &str,
    written: Timestamp,
    ratios: [usize; 3],
    split: usize,
    known: bool,
) -> Fact {
    let issued = |asset: AssetId, k: usize, ratio: &str| zeretra_cost_basis_core::Issued {
        asset,
        ratio: Decimal::parse(ratio).unwrap(),
        basis_fraction: known
            .then(|| Decimal::parse_value(SPLITS[split % SPLITS.len()][k]).unwrap()),
    };
    Fact {
        id: id(name.into()),
        occurred_at: written,
        source: "test".into(),
        source_sequence: None,
        body: Body::Reorganization {
            from: xyz(),
            outputs: vec![
                issued(xyz(), 0, RATIOS[ratios[0] % RATIOS.len()]),
                issued(abc(), 1, RATIOS[ratios[1] % RATIOS.len()]),
            ],
            cash: Some(issued(usd(), 2, ["1.00", "0.50", "2.25"][ratios[2] % 3])),
        },
    }
}

/// Rebases, adjustments and reorganizations at random seconds, for the resume property.
fn corporate(ops: usize) -> impl Strategy<Value = Vec<Fact>> {
    let span = ops * 10 + 10;
    let one = (
        0usize..3,
        0..span,
        0usize..2,
        1u64..20,
        any::<bool>(),
        any::<bool>(),
        (0usize..6, 0usize..6, 0usize..3),
        0usize..5,
    );
    prop::collection::vec(one, 0..5).prop_map(|picked| {
        picked
            .into_iter()
            .enumerate()
            .map(
                |(n, (kind, second, acct, qty, increase, in_usd, (r0, r1, r2), split))| {
                    let (asset, qty) = if in_usd {
                        (usd(), cents(qty * 37))
                    } else {
                        (xyz(), whole(qty))
                    };
                    match kind {
                        0 => changed(
                            &format!("rb{n}"),
                            at(second),
                            acct,
                            asset,
                            qty,
                            increase,
                            false,
                        ),
                        1 => changed(
                            &format!("aj{n}"),
                            at(second),
                            acct,
                            asset,
                            qty,
                            increase,
                            true,
                        ),
                        _ => {
                            reorganize(&format!("rg{n}"), at(second), [r0, r1, r2], split, increase)
                        }
                    }
                },
            )
            .collect()
    })
}

/// Largest remainder, as the engine splits whole units (§5): ties to the first.
fn decimal_ratio(text: &str) -> BigRational {
    let (int, frac) = text.split_once('.').unwrap_or((text, ""));
    let digits: BigInt = format!("{int}{frac}").parse().unwrap();
    BigRational::new(digits, BigInt::from(10u64.pow(frac.len() as u32)))
}

fn shares(total: &BigInt, weights: &[BigInt]) -> Vec<BigInt> {
    let sum: BigInt = weights.iter().sum();
    let exact: Vec<BigRational> = weights
        .iter()
        .map(|w| BigRational::new(total * w, sum.clone()))
        .collect();
    let mut out: Vec<BigInt> = exact.iter().map(|e| e.floor().to_integer()).collect();
    let mut extra: BigInt = total - out.iter().sum::<BigInt>();
    let mut order: Vec<usize> = (0..exact.len()).collect();
    order.sort_by(|&a, &b| {
        (&exact[b] - exact[b].floor())
            .cmp(&(&exact[a] - exact[a].floor()))
            .then(a.cmp(&b))
    });
    for i in order {
        if extra == BigInt::from(0) {
            break;
        }
        out[i] += 1;
        extra -= 1;
    }
    out
}

/// A snapshot of `qty` base units (negative: owed) of XYZ or USD in `acct`.
fn snapshot(name: &str, written: Timestamp, acct: usize, in_usd: bool, qty: i64) -> Fact {
    let magnitude = qty.unsigned_abs();
    let (asset, qty) = if in_usd {
        (usd(), value_cents(magnitude))
    } else {
        (xyz(), Decimal::parse_value(&magnitude.to_string()).unwrap())
    };
    Fact {
        id: id(name.into()),
        occurred_at: written,
        source: "test".into(),
        source_sequence: None,
        body: Body::BalanceSnapshot {
            account: account(acct),
            asset,
            qty,
            negative: magnitude > 0 && qty_negative(name),
        },
    }
}

fn qty_negative(name: &str) -> bool {
    name.ends_with('n')
}

/// Snapshots at whole seconds (sorting after every fact there) and between them.
fn snapshots(ops: usize) -> impl Strategy<Value = Vec<Fact>> {
    let span = ops * 10 + 10;
    prop::collection::vec(
        (0..span, any::<bool>(), 0usize..2, any::<bool>(), -30i64..30),
        0..6,
    )
    .prop_map(|picked| {
        picked
            .into_iter()
            .enumerate()
            .map(|(n, (second, between, acct, in_usd, qty))| {
                let written = if between {
                    half_after(second)
                } else {
                    at(second)
                };
                let name = format!("bs{n}{}", if qty < 0 { "n" } else { "p" });
                snapshot(&name, written, acct, in_usd, qty)
            })
            .collect()
    })
}

/// A result without what snapshots add: their entries, the diagnostics at them, and the cut a
/// later snapshot moves.
fn without_snapshots(mut r: ComputeResult) -> ComputeResult {
    r.reconciliation.clear();
    r.checkpoint.cut = None;
    r.checkpoint.assets.clear(); // a snapshot uses its asset: a scale correction re-renders it

    r.diagnostics.retain(|d| !d.at.as_str().starts_with("bs"));
    r
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// A snapshot observes (§12): adding any changes no number, open node, checkpoint or other
    /// diagnostic, and each gets exactly one reconciliation entry.
    #[test]
    fn a_snapshot_changes_nothing(
        (ops, snaps) in history(None, true, true).prop_flat_map(|ops| { let n = ops.len(); (Just(ops), snapshots(n)) }),
        method in method(),
    ) {
        let mut with = facts(&ops);
        with.extend(snaps.iter().cloned());
        let with = run(method, with);
        prop_assert_eq!(with.reconciliation.len(), snaps.len());
        prop_assert_eq!(without_snapshots(with), without_snapshots(run(method, facts(&ops))));
    }

    /// The balance is what the facts state, whatever the method (§12): every snapshot's computed
    /// balance is the same in every book, with rebases, adjustments and reorganizations too.
    /// Where the scope isn't blocked it's what's open there, less every shortfall raised there:
    /// negative when more left than came in; and what's held is exactly what's open.
    #[test]
    fn the_balance_is_what_the_facts_state(
        (ops, actions) in history(None, true, true)
            .prop_flat_map(|ops| { let n = ops.len(); (Just(ops), corporate(n)) }),
        when in any::<prop::sample::Index>(),
        acct in 0usize..2,
        in_usd in any::<bool>(),
        between in any::<bool>(),
    ) {
        let second = when.index(ops.len() * 10 + 10);
        let written = if between { half_after(second) } else { at(second) };
        let snap = snapshot("bsp", written.clone(), acct, in_usd, 0);
        let scope = Scope { account: account(acct), asset: if in_usd { usd() } else { xyz() } };
        let mut all = facts(&ops);
        all.extend(actions);
        all.push(snap);
        let mut computed = BTreeSet::new();
        for method in METHODS {
            let mut req = request(method, all.clone());
            req.as_of = Some(written.clone());
            let r = compute(&req).expect("valid");
            prop_assert_eq!(r.reconciliation.len(), 1);
            let balance = r.reconciliation[0].computed.clone();
            computed.insert(balance.clone());
            if r.checkpoint.blocked.contains(&scope) {
                continue;
            }
            let (open, _) = holdings(&r.checkpoint);
            let open: BigInt = open.iter().filter(|((s, _), _)| *s == scope).map(|(_, q)| q).sum();
            let short: BigInt = r
                .diagnostics
                .iter()
                .filter(|d| d.kind == DiagnosticKind::Shortfall && d.scope.as_ref() == Some(&scope))
                .map(|d| d.qty.clone().expect("a shortfall's quantity"))
                .sum();
            // What's held, in every book, is what this one's lots hold.
            let held = r
                .checkpoint
                .balances
                .iter()
                .find(|b| b.scope == scope)
                .map(|b| b.held.clone())
                .unwrap_or_default();
            prop_assert_eq!(&held, &open, "{:?}", method);
            prop_assert_eq!(balance, open - short, "{:?}", method);
        }
        prop_assert_eq!(computed.len(), 1);
    }

    /// Resuming equals computing from zero with snapshots at any second, on either side of a cut.
    #[test]
    fn resume_equals_full_with_snapshots(
        (ops, snaps, actions) in history(None, true, true)
            .prop_flat_map(|ops| { let n = ops.len(); (Just(ops), snapshots(n), corporate(n)) }),
        method in method(),
        picks in prop::collection::vec(any::<prop::sample::Index>(), 1..4),
        minimal in any::<bool>(),
    ) {
        let mut all = facts(&ops);
        all.extend(snaps);
        all.extend(actions);
        let full = run(method, all.clone());
        prop_assert_eq!(in_pieces(method, &all, &cuts(&ops, &picks), minimal), full);
    }

    /// An adjustment is a transfer no link explains (§9.8): more is a dangling transfer in (a
    /// declaration supplies its basis the same way), less a dangling transfer out, with the same
    /// ID, time and quantity: every output is the same.
    #[test]
    fn an_adjustment_is_a_transfer_nothing_explains(
        (ops, picks) in history(None, true, true).prop_flat_map(|ops| {
            let n = ops.len();
            (Just(ops), prop::collection::vec(
                (0..n * 10 + 10, 0usize..2, 1u64..20, any::<bool>(), any::<bool>(), prop::option::of(0u64..50_000)),
                1..5,
            ))
        }),
        method in method(),
    ) {
        let mut with = facts(&ops);
        let mut without = facts(&ops);
        for (n, (second, acct, qty, in_usd, increase, declared)) in picks.into_iter().enumerate() {
            let (asset, qty) = if in_usd { (usd(), cents(qty * 37)) } else { (xyz(), whole(qty)) };
            let name = format!("aj{n}");
            let a = changed(&name, half_after(second), acct, asset, qty, increase, true);
            without.push(as_transfer(&a));
            with.push(a);
            if let (true, Some(cost)) = (increase, declared) {
                let d = declaration(&format!("dj{n}"), &id(name), cost, None, at(second));
                with.push(d.clone());
                without.push(d);
            }
        }
        prop_assert_eq!(run(method, with), run(method, without));
    }

    /// A rebase rescales its scope (§9.6): up to it nothing changes; at it, the scope holds the
    /// new balance, each origin its share by largest remainder (an origin with none is gone),
    /// at exactly the scope's cost before, with no realization or diagnostic, and every other
    /// scope is untouched. When it can't rescale (the reporting currency, a blocked scope,
    /// nothing held, nothing left) it's exactly a transfer no link explains.
    #[test]
    fn a_rebase_rescales_or_is_a_transfer(
        ops in history(None, true, true),
        method in method(),
        when in any::<prop::sample::Index>(),
        acct in 0usize..2,
        qty in 1u64..20,
        increase in any::<bool>(),
        in_usd in prop::bool::weighted(0.2),
    ) {
        let instant = half_after(when.index(ops.len() * 10 + 10));
        let (asset, change) = if in_usd { (usd(), BigInt::from(qty * 37)) } else { (xyz(), BigInt::from(qty)) };
        let decimal = if in_usd { cents(qty * 37) } else { whole(qty) };
        let rebase = changed("rb", instant.clone(), acct, asset.clone(), decimal, increase, false);
        let scope = Scope { account: account(acct), asset };
        let compute_at = |extra: Option<Fact>| {
            let mut all = facts(&ops);
            all.extend(extra);
            let mut req = request(method, all);
            req.as_of = Some(instant.clone());
            compute(&req).expect("valid")
        };
        let before = compute_at(None);
        let (qty_before, cost_before) = holdings(&before.checkpoint);
        let mine: Vec<(String, BigInt)> = qty_before
            .iter()
            .filter(|((s, _), q)| *s == scope && **q != BigInt::from(0))
            .map(|((_, o), q)| (o.clone(), q.clone()))
            .collect();
        let held: BigInt = mine.iter().map(|(_, q)| q).sum();
        let after_qty = if increase { &held + &change } else { &held - &change };
        let blocked = before.checkpoint.blocked.contains(&scope);
        if in_usd || blocked || held == BigInt::from(0) || after_qty <= BigInt::from(0) {
            let mut a = facts(&ops);
            a.push(rebase.clone());
            let mut b = facts(&ops);
            b.push(as_transfer(&rebase));
            prop_assert_eq!(run(method, a), run(method, b));
            return Ok(());
        }
        let after = compute_at(Some(rebase));
        prop_assert_eq!(&after.realizations, &before.realizations);
        prop_assert_eq!(&after.diagnostics, &before.diagnostics);
        let (qty_after, cost_after) = holdings(&after.checkpoint);
        for ((s, o), q) in &qty_before {
            if *s != scope {
                prop_assert_eq!(qty_after.get(&(s.clone(), o.clone())), Some(q));
            }
        }
        for (s, c) in &cost_before {
            prop_assert_eq!(cost_after.get(s), Some(c), "{:?}", s);
        }
        let weights: Vec<BigInt> = mine.iter().map(|(_, q)| q.clone()).collect();
        let expected: BTreeMap<String, BigInt> = mine
            .iter()
            .zip(shares(&after_qty, &weights))
            .filter(|(_, q)| *q != BigInt::from(0))
            .map(|((o, _), q)| (o.clone(), q))
            .collect();
        let actual: BTreeMap<String, BigInt> = qty_after
            .iter()
            .filter(|((s, _), q)| *s == scope && **q != BigInt::from(0))
            .map(|((_, o), q)| (o.clone(), q.clone()))
            .collect();
        prop_assert_eq!(actual, expected);
    }

    /// A reorganization divides exactly (§9.7): each account's XYZ is replaced by floor(Q ×
    /// ratio) of each output, the cash is realized against what it pays, and every cost is
    /// conserved: the outputs' new cost plus the realized basis is exactly the XYZ cost before;
    /// when every part issues something, each takes its fraction, to 18 decimals per slice (§5).
    /// Without fractions every
    /// output's cost and the realized basis are unknown.
    #[test]
    fn a_reorganization_divides_exactly(
        ops in history(None, true, true),
        method in method(),
        when in any::<prop::sample::Index>(),
        ratios in (0usize..6, 0usize..6, 0usize..3),
        split in 0usize..5,
        known in prop::bool::weighted(0.8),
    ) {
        let instant = half_after(when.index(ops.len() * 10 + 10));
        let ratios = [ratios.0, ratios.1, ratios.2];
        let reorg = reorganize("rg", instant.clone(), ratios, split, known);
        let compute_at = |extra: Option<Fact>| {
            let mut all = facts(&ops);
            all.extend(extra);
            let mut req = request(method, all);
            req.as_of = Some(instant.clone());
            compute(&req).expect("valid")
        };
        let before = compute_at(None);
        let after = compute_at(Some(reorg));
        prop_assert_eq!(&after.realizations[..before.realizations.len()], &before.realizations[..]);
        let realized = &after.realizations[before.realizations.len()..];
        prop_assert!(realized.iter().all(|r| r.event == id("rg".into())));
        let (qty_before, cost_before) = holdings(&before.checkpoint);
        let (qty_after, cost_after) = holdings(&after.checkpoint);
        let total = |q: &BTreeMap<(Scope, String), BigInt>, s: &Scope| -> BigInt {
            q.iter().filter(|((x, _), _)| x == s).map(|(_, v)| v).sum()
        };
        let ratio = |r: &str| decimal_ratio(r);
        let fractions = SPLITS[split % SPLITS.len()].map(decimal_ratio);
        let zero = BigRational::from_integer(0.into());
        for a in 0..2 {
            let at_scope = |asset: AssetId| Scope { account: account(a), asset };
            let (x, b, u) = (at_scope(xyz()), at_scope(abc()), at_scope(usd()));
            let blocked = |s: &Scope| before.checkpoint.blocked.contains(s);
            let held = total(&qty_before, &x);
            if blocked(&x) || held == BigInt::from(0) {
                continue;
            }
            let issue = |r: BigRational, scale: u32| -> BigInt {
                (BigRational::from_integer(held.clone()) * r * BigRational::from_integer(BigInt::from(10u32.pow(scale)))).floor().to_integer()
            };
            let to_xyz = issue(ratio(RATIOS[ratios[0]]), 0);
            let to_abc = issue(ratio(RATIOS[ratios[1]]), 0);
            let cash = issue(ratio(["1.00", "0.50", "2.25"][ratios[2]]), 2);
            prop_assert_eq!(total(&qty_after, &x), to_xyz.clone());
            if !blocked(&b) {
                prop_assert_eq!(total(&qty_after, &b), total(&qty_before, &b) + &to_abc);
            }
            if !blocked(&u) {
                prop_assert_eq!(total(&qty_after, &u), total(&qty_before, &u) + &cash);
            }
            // Every origin issued was held.
            for ((s, o), q) in &qty_after {
                if (*s == x || *s == b) && *q != BigInt::from(0) && qty_before.get(&(s.clone(), o.clone())) != Some(q) {
                    prop_assert!(qty_before.contains_key(&(x.clone(), o.clone())), "{} wasn't held", o);
                }
            }
            let r = realized.iter().find(|r| r.scope == x);
            prop_assert_eq!(r.is_some(), cash != BigInt::from(0));
            if let Some(r) = r {
                prop_assert_eq!(&r.qty, &held);
                prop_assert_eq!(r.proceeds.as_ref().map(|p| p.exact.clone()), Some(BigRational::new(cash.clone(), 100.into())));
            }
            let basis = r.map(|r| r.basis.as_ref().map(|b| b.exact.clone()));
            if !known {
                if to_xyz != BigInt::from(0) {
                    prop_assert_eq!(cost_after.get(&x).cloned().flatten(), None);
                }
                if let Some(b) = basis {
                    prop_assert_eq!(b, None);
                }
                continue;
            }
            let (Some(old), true) = (cost_before[&x].clone(), !blocked(&b) && !blocked(&u)) else {
                continue;
            };
            let new_xyz = cost_after.get(&x).cloned().flatten().unwrap_or(zero.clone());
            let new_abc = match (cost_after.get(&b).cloned().flatten(), cost_before.get(&b).cloned().unwrap_or(Some(zero.clone()))) {
                (Some(a), Some(b)) => a - b,
                _ => continue,
            };
            let basis = basis.flatten().unwrap_or(zero.clone());
            let issued = [&to_xyz, &to_abc, &cash].iter().zip(&fractions).filter(|(q, f)| ***q != BigInt::from(0) && **f != zero).count();
            if issued == 0 {
                continue; // nothing to receive it: the cost leaves tracking
            }
            prop_assert_eq!(&new_xyz + &new_abc + &basis, old.clone());
            if [&to_xyz, &to_abc, &cash].iter().all(|q| **q != BigInt::from(0)) {
                // Each slice spent (a lot, or a pool's origin) is kept to 18 decimals, then
                // divided by the fractions, the last part taking what's left (§5): each part is
                // its fraction within 1.5·10^-18 per slice.
                let slices = before.checkpoint.lots.iter().filter(|l| l.scope == x).count()
                    + before
                        .checkpoint
                        .pools
                        .iter()
                        .filter(|p| p.scope == x)
                        .map(|p| p.parts.len())
                        .sum::<usize>();
                let within = BigRational::new(BigInt::from(3 * slices), BigInt::from(2) * BigInt::from(10).pow(18));
                for (got, f) in [(new_xyz, &fractions[0]), (new_abc, &fractions[1]), (basis, &fractions[2])] {
                    let off = got - &old * f;
                    if *f == zero {
                        prop_assert_eq!(off, zero.clone()); // a part of weight 0 costs exactly 0
                    } else {
                        prop_assert!(num_traits::Signed::abs(&off) <= within, "{} off its fraction", off);
                    }
                }
            }
        }
    }

    /// Resuming equals computing from zero with rebases, adjustments and reorganizations at any
    /// second, on either side of a cut.
    #[test]
    fn resume_equals_full_with_corporate_actions(
        (ops, actions) in history(None, true, true)
            .prop_flat_map(|ops| { let n = ops.len(); (Just(ops), corporate(n)) }),
        method in method(),
        picks in prop::collection::vec(any::<prop::sample::Index>(), 1..4),
        minimal in any::<bool>(),
    ) {
        let mut all = facts(&ops);
        all.extend(actions);
        let full = run(method, all.clone());
        prop_assert_eq!(in_pieces(method, &all, &cuts(&ops, &picks), minimal), full);
    }

    /// A switch converts exactly (§10.1): up to it, nothing changes; at it, every open cost
    /// outside the new currency is multiplied by the rate (in a blocked scope, nothing is), and
    /// the new currency's holdings, in a scope or on their way to one, are realized in the old
    /// currency at their quantity over the rate against what they cost, keeping every origin's
    /// quantity and reopening at their quantity.
    #[test]
    fn a_switch_converts_exactly(
        ops in history(None, true, true),
        method in method(),
        when in any::<prop::sample::Index>(),
        to_xyz in any::<bool>(),
        pick in 0usize..12,
        inverted in any::<bool>(),
        mid_transfer in any::<bool>(),
    ) {
        let to = if to_xyz { xyz() } else { abc() };
        // Half the time, inside a linked transfer: between its out and a later in.
        let moving: Vec<usize> = ops
            .iter()
            .enumerate()
            .filter(|(_, op)| matches!(op, Op::Move { delay, .. } if *delay > 0))
            .map(|(i, _)| i * 10)
            .collect();
        let instant = if mid_transfer && !moving.is_empty() {
            half_after(moving[when.index(moving.len())])
        } else {
            half_after(when.index(ops.len() * 10 + 10))
        };
        let (obs, r) = rate("o", &usd(), &to, pick, inverted, &id("c".into()));
        let compute_at = |switching: bool| {
            let mut all = facts(&ops);
            all.push(second("p", instant.clone(), half_after(ops.len() * 10 + 20)));
            if switching {
                all.push(switch_to("c", to.clone(), "p", at(0)));
                all.push(obs.clone());
            }
            let mut req = request(method, all);
            req.as_of = Some(instant.clone());
            compute(&req).expect("valid")
        };
        let (before, after) = (compute_at(false), compute_at(true));
        let at_switch: Vec<_> = after.realizations[before.realizations.len()..].to_vec();
        prop_assert_eq!(&after.realizations[..before.realizations.len()], &before.realizations[..]);
        prop_assert_eq!(&after.diagnostics, &before.diagnostics);
        prop_assert!(at_switch.iter().all(|x| x.event == id("c".into()) && x.currency == usd()));
        prop_assert_eq!(after.checkpoint.currency.clone(), to.clone());

        let (qty_before, cost_before) = holdings(&before.checkpoint);
        let (qty_after, cost_after) = holdings(&after.checkpoint);
        prop_assert_eq!(&qty_after, &qty_before);
        let blocked: BTreeSet<&Scope> = before.checkpoint.blocked.iter().collect();
        let held: BTreeMap<&Scope, BigInt> = qty_before.iter().fold(BTreeMap::new(), |mut m, ((s, _), q)| {
            *m.entry(s).or_insert_with(|| BigInt::from(0)) += q;
            m
        });
        for (scope, cost) in &cost_before {
            let converted = if blocked.contains(scope) {
                cost.clone()
            } else if scope.asset == to {
                Some(BigRational::from_integer(held[scope].clone()))
            } else {
                cost.as_ref().map(|c| c * &r)
            };
            prop_assert_eq!(cost_after.get(scope), Some(&converted), "{:?}", scope);
        }
        // What's on its way: costs converted, or the new currency's at its quantity.
        let arriving: BTreeMap<FactId, AssetId> = facts(&ops)
            .into_iter()
            .filter_map(|f| match f.body {
                Body::TransferIn(t) => Some((f.id, t.asset)),
                _ => None,
            })
            .collect();
        prop_assert_eq!(before.checkpoint.transit.len(), after.checkpoint.transit.len());
        let mut realized_transit = Vec::new();
        for (b, a) in before.checkpoint.transit.iter().zip(&after.checkpoint.transit) {
            prop_assert_eq!(&b.into, &a.into);
            let (Some(bg), Some(ag)) = (&b.groups, &a.groups) else {
                prop_assert_eq!(&b.groups, &a.groups);
                continue;
            };
            let new = arriving[&b.into] == to;
            for (bp, ap) in bg.iter().zip(ag) {
                prop_assert_eq!(&bp.qty, &ap.qty);
                let expected = if new {
                    Some(BigRational::from_integer(bp.qty.clone()))
                } else {
                    bp.cost.as_ref().map(|c| c * &r)
                };
                prop_assert_eq!(&ap.cost, &expected);
            }
            if new && !bg.is_empty() {
                realized_transit.push(bg.clone());
            }
        }
        // One realization per scope of the new currency held, then one per transit of it.
        let scopes: Vec<&Scope> = held
            .iter()
            .filter(|(s, q)| s.asset == to && !blocked.contains(*s) && **q != BigInt::from(0))
            .map(|(s, _)| *s)
            .collect();
        prop_assert_eq!(at_switch.len(), scopes.len() + realized_transit.len());
        for (x, scope) in at_switch.iter().zip(&scopes) {
            prop_assert_eq!(&x.scope, *scope);
            prop_assert_eq!(&x.qty, &held[*scope]);
            prop_assert_eq!(x.basis.as_ref().map(|b| b.exact.clone()), cost_before[*scope].clone());
        }
        for (x, groups) in at_switch[scopes.len()..].iter().zip(&realized_transit) {
            let qty: BigInt = groups.iter().map(|g| &g.qty).sum();
            prop_assert_eq!(&x.qty, &qty);
            let cost = groups.iter().try_fold(BigRational::from_integer(0.into()), |acc, g| Some(acc + g.cost.as_ref()?));
            prop_assert_eq!(x.basis.as_ref().map(|b| b.exact.clone()), cost);
        }
        for x in &at_switch {
            let worth = BigRational::from_integer(x.qty.clone()) / &r;
            prop_assert_eq!(x.proceeds.as_ref().map(|p| p.exact.clone()), Some(worth));
        }
    }

    /// After a switch, the new currency is the reporting currency (§6): every realization of it
    /// (other than at the switch) has proceeds exactly its basis, and every entry is in the
    /// currency in force at its event.
    #[test]
    fn after_a_switch_its_currency_gains_nothing(
        ops in history(None, true, true),
        method in method(),
        when in any::<prop::sample::Index>(),
        pick in 0usize..12,
    ) {
        let instant = half_after(when.index(ops.len() * 10 + 10));
        let (obs, _) = rate("o", &usd(), &xyz(), pick, false, &id("c".into()));
        let mut all = facts(&ops);
        all.push(second("p", instant.clone(), half_after(ops.len() * 10 + 20)));
        all.push(switch_to("c", xyz(), "p", at(0)));
        all.push(obs);
        let result = run(method, all.clone());
        let when_of: BTreeMap<FactId, Timestamp> =
            all.iter().map(|f| (f.id.clone(), f.occurred_at.clone())).collect();
        let mut switched = false;
        for x in &result.realizations {
            if x.event == id("c".into()) {
                switched = true;
                prop_assert_eq!(&x.currency, &usd());
                continue;
            }
            // A linked transfer in may be folded later than it occurred, never earlier.
            let after = switched || when_of[&x.event] > instant;
            prop_assert_eq!(&x.currency, if after { &xyz() } else { &usd() }, "{:?}", x.event);
            if after && x.scope.asset == xyz() {
                prop_assert_eq!(x.proceeds.as_ref().map(|p| &p.exact), x.basis.as_ref().map(|b| &b.exact));
                prop_assert_eq!(&x.gain, &Some(BigInt::from(0)));
            }
        }
        for o in &result.open {
            prop_assert_eq!(&o.currency, &xyz());
            if o.scope.asset == xyz() {
                prop_assert_eq!(o.cost.as_ref().map(|c| c.exact.clone()), Some(BigRational::from_integer(o.qty.clone())));
            }
        }
    }

    /// Electing the reporting currency in force changes no output, priced or not.
    #[test]
    fn electing_the_currency_in_force_changes_nothing(
        ops in history(None, true, true),
        method in method(),
        when in any::<prop::sample::Index>(),
        priced in any::<bool>(),
    ) {
        let start = when.index(ops.len() * 10 + 10);
        let mut all = facts(&ops);
        all.push(second("p", at(start), at(start + 1)));
        all.push(switch_to("c", usd(), "p", at(0)));
        if priced {
            all.push(rate("o", &xyz(), &usd(), 3, false, &id("c".into())).0);
        }
        let with = run(method, all);
        let without = run(method, facts(&ops));
        prop_assert_eq!(
            (with.realizations, with.income, with.expenses, with.open, with.diagnostics),
            (without.realizations, without.income, without.expenses, without.open, without.diagnostics)
        );
    }

    /// Resuming equals computing from zero with reporting-currency switches, priced or not,
    /// written on either side of a cut: the checkpoint carries the currency in force.
    #[test]
    fn resume_equals_full_with_switches(
        (ops, switches) in history(None, true, true)
            .prop_flat_map(|ops| { let n = ops.len(); (Just(ops), switches(n)) }),
        method in method(),
        picks in prop::collection::vec(any::<prop::sample::Index>(), 1..4),
        minimal in any::<bool>(),
    ) {
        let mut all = facts(&ops);
        all.extend(switches);
        let full = run(method, all.clone());
        prop_assert_eq!(in_pieces(method, &all, &cuts(&ops, &picks), minimal), full);
    }

    /// Filing elections change no number (§10.2): realizations, income, expenses, open holdings
    /// and diagnostics are those without them, and the result lists exactly the periods this
    /// book's regime is elected for, by start; resuming gives the same list.
    #[test]
    fn filing_elections_change_nothing(
        (ops, (filings, filed)) in history(None, true, true)
            .prop_flat_map(|ops| { let n = ops.len(); (Just(ops), filings(n)) }),
        method in method(),
        picks in prop::collection::vec(any::<prop::sample::Index>(), 1..4),
        minimal in any::<bool>(),
    ) {
        let mut all = facts(&ops);
        all.extend(filings);
        let with = run(method, all.clone());
        let without = run(method, facts(&ops));
        prop_assert_eq!(&with.filing, &filed);
        prop_assert_eq!(
            (&with.realizations, &with.income, &with.expenses, &with.open, &with.diagnostics),
            (&without.realizations, &without.income, &without.expenses, &without.open, &without.diagnostics)
        );
        prop_assert_eq!(in_pieces(method, &all, &cuts(&ops, &picks), minimal), with);
    }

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
    /// what's open, plus what was realized, plus what was paid as expenses, equals what came in.
    /// Fees are paid with buys and transfers (capitalized) or on their own (expenses); expenses
    /// and slashes spend too (a slash realizes at 0, or is an expense in the reporting currency).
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
        let expensed: BigRational =
            result.expenses.iter().map(|e| e.cost.clone().unwrap().exact).sum();
        prop_assert_eq!(open + realized + expensed, came_in);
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

    /// Elections keep resume = full (§14.5): with elections anywhere, for any targets and methods,
    /// the pieces equal the whole, whichever side of a cut an election falls on.
    #[test]
    fn resume_equals_full_with_elections(
        (ops, elections) in history(None, true, true)
            .prop_flat_map(|ops| { let n = ops.len(); (Just(ops), elections(n, &METHODS)) }),
        method in method(),
        picks in prop::collection::vec(any::<prop::sample::Index>(), 1..4),
        minimal in any::<bool>(),
    ) {
        let mut all = facts(&ops);
        all.extend(elections);
        let full = run(method, all.clone());
        prop_assert_eq!(in_pieces(method, &all, &cuts(&ops, &picks), minimal), full);
    }

    /// Declaring an intake's cost and date is the same as recording them with it (§9): every gift
    /// (an unlinked transfer in) given a declaration, written at any second, computes like an
    /// opening balance of the same ID with that basis and date: the same realizations, open
    /// nodes and diagnostics.
    #[test]
    fn declaring_a_gift_is_opening_it_with_a_basis(
        ops in history(None, true, true),
        method in method(),
        picks in prop::collection::vec((any::<bool>(), 0u64..1_000_000, 0usize..400, 0usize..400), 40),
    ) {
        let mut declared = facts(&ops);
        let mut opened = declared.clone();
        let mut n = 0;
        for (i, op) in ops.iter().enumerate() {
            let (Op::Gift { acct, units }, (true, cost, back, written)) = (op, picks[i]) else {
                continue;
            };
            let gift = id(format!("f{i:03}"));
            let date = at((i * 10).saturating_sub(back));
            declared.push(declaration(&format!("d{n}"), &gift, cost, Some(date.clone()), at(written)));
            n += 1;
            let f = opened.iter_mut().find(|f| f.id == gift).expect("the gift");
            f.body = Body::OpeningBalance {
                account: account(*acct),
                asset: xyz(),
                qty: whole(*units),
                basis: Some(Amount { asset: usd(), qty: value_cents(cost) }),
                acquired_at: Some(date),
            };
        }
        let (got, want) = (run(method, declared), run(method, opened));
        prop_assert_eq!(got.realizations, want.realizations);
        prop_assert_eq!(got.open, want.open);
        prop_assert_eq!(got.diagnostics, want.diagnostics);
    }

    /// Resuming equals computing from zero with opening balances and declarations, valid or not,
    /// written on either side of a cut: a declaration is read before the fold, like a link.
    #[test]
    fn resume_equals_full_with_declarations(
        ops in history(None, true, true),
        method in method(),
        picks in prop::collection::vec(
            (any::<prop::sample::Index>(), 0u64..1_000_000, prop::option::of(0usize..400), 0usize..400),
            0..6,
        ),
        cut_picks in prop::collection::vec(any::<prop::sample::Index>(), 1..4),
        minimal in any::<bool>(),
    ) {
        let mut all = facts(&ops);
        let declared = declarations(&all, &picks);
        all.extend(declared);
        let full = run(method, all.clone());
        prop_assert_eq!(in_pieces(method, &all, &cuts(&ops, &cut_picks), minimal), full);
    }

    /// A price observed for an exchange is its valuation (§9.2): every valued swap either keeps
    /// its own valuation or has it replaced by an observation of the same value (of either side,
    /// by any observer, written at any second); with observations of lower ranks, and of the
    /// given side when the received side is priced, at any price, it computes exactly as before.
    /// A user's override is flagged on the swap's realization, and nothing else is.
    #[test]
    fn a_price_for_the_event_is_its_valuation(
        ops in history(None, true, true),
        method in method(),
        picks in prop::collection::vec(
            (0usize..4, 0usize..400, prop::collection::vec((any::<bool>(), 1u64..100_000), 0..3)),
            40,
        ),
    ) {
        let want = run(method, facts(&ops));
        let mut priced = facts(&ops);
        let mut overridden = BTreeSet::new();
        let mut n = 0;
        let mut written = Vec::new();
        for (i, op) in ops.iter().enumerate() {
            let Op::Swap { cents_each, by_get, valued: true, .. } = *op else {
                continue;
            };
            let (rank, second, noise) = &picks[i];
            let swap = id(format!("f{i:03}"));
            let side = |get: bool| if get { abc() } else { xyz() };
            let mut add = |asset, price, observer| {
                written.push(observation(
                    &format!("p{n}"), asset, usd(), price, observer, Some(&swap), at(*second),
                ));
                n += 1;
            };
            // Rank 1 is the swap's own valuation, between a user's override and a venue's price.
            let lower: &[Observer] = if *rank == 1 {
                &OBSERVERS[1..]
            } else {
                let observer = OBSERVERS[if *rank == 0 { 0 } else { rank - 1 }];
                let f = priced.iter_mut().find(|f| f.id == swap).expect("the swap");
                let Body::Exchange(x) = &mut f.body else { unreachable!() };
                x.valuation = None;
                if observer == Observer::User {
                    overridden.insert(swap.clone());
                }
                add(side(by_get), cents(cents_each), observer);
                for (_, price) in noise.iter().filter(|_| by_get) {
                    // At the deciding rank, the side it doesn't prefer.
                    add(side(false), cents(*price), observer);
                }
                &OBSERVERS[OBSERVERS.iter().position(|o| *o == observer).unwrap() + 1..]
            };
            for (get, price) in noise {
                for o in lower {
                    add(side(*get), cents(*price), *o);
                }
            }
        }
        priced.extend(written);
        let mut got = run(method, priced);
        for r in &mut got.realizations {
            prop_assert_eq!(r.override_valued, overridden.contains(&r.event), "{}", r.event);
            r.override_valued = false;
        }
        prop_assert_eq!(got.realizations, want.realizations);
        prop_assert_eq!(got.open, want.open);
        prop_assert_eq!(got.diagnostics, want.diagnostics);
    }

    /// A basis in another currency, converted by a price observed for the intake, is the
    /// converted basis stated (§9.2): every opening balance with a basis, restated as a quantity
    /// of ABC with an ABC price (read directly or inverted, by any observer, written at any
    /// second) of the same value, computes exactly as before.
    #[test]
    fn converting_a_basis_is_stating_it(
        ops in history(None, true, true),
        method in method(),
        picks in prop::collection::vec(
            (any::<bool>(), 0u64..2_000, 0usize..12, any::<bool>(), 0usize..3, 0usize..400),
            40,
        ),
    ) {
        let mut stated = facts(&ops);
        let mut converted = stated.clone();
        let mut n = 0;
        for (i, op) in ops.iter().enumerate() {
            let (Op::Open { basis: Some(_), .. }, (true, units, price, inverse, observer, written)) =
                (op, picks[i])
            else {
                continue;
            };
            let (cents_each, inverted) = INVERTIBLE[price];
            let open = id(format!("f{i:03}"));
            let set = |facts: &mut Vec<Fact>, basis: Amount| {
                let f = facts.iter_mut().find(|f| f.id == open).expect("the opening balance");
                let Body::OpeningBalance { basis: b, .. } = &mut f.body else { unreachable!() };
                *b = Some(basis);
            };
            set(&mut stated, Amount { asset: usd(), qty: value_cents(units * cents_each) });
            set(
                &mut converted,
                Amount { asset: abc(), qty: Decimal::parse_value(&units.to_string()).unwrap() },
            );
            let (asset, quote, price) = if inverse {
                (usd(), abc(), Decimal::parse(inverted).unwrap())
            } else {
                (abc(), usd(), cents(cents_each))
            };
            converted.push(observation(
                &format!("p{n}"), asset, quote, price, OBSERVERS[observer], Some(&open), at(written),
            ));
            n += 1;
        }
        let (got, want) = (run(method, converted), run(method, stated));
        prop_assert_eq!(got.realizations, want.realizations);
        prop_assert_eq!(got.open, want.open);
        prop_assert_eq!(got.diagnostics, want.diagnostics);
    }

    /// Resuming equals computing from zero with price observations of any pair, by any
    /// observer, for any fact (one that isn't there, or none), written on either side of a cut:
    /// an observation is read before the fold, like a declaration.
    #[test]
    fn resume_equals_full_with_prices(
        ops in history(None, true, true),
        method in method(),
        picks in prop::collection::vec(
            (any::<prop::sample::Index>(), any::<bool>(), any::<u8>(), 1u64..100_000, 0usize..3, 0usize..400),
            0..10,
        ),
        cut_picks in prop::collection::vec(any::<prop::sample::Index>(), 1..4),
        minimal in any::<bool>(),
    ) {
        let mut all = facts(&ops);
        let observed = observations(&all, &picks);
        all.extend(observed);
        let full = run(method, all.clone());
        prop_assert_eq!(in_pieces(method, &all, &cuts(&ops, &cut_picks), minimal), full);
    }

    /// A fee recorded on its own and naming an exchange is paid exactly like the exchange's own
    /// fee (§9.4): any exchange given a fee in any asset, recorded inline or as one or two `Fee`
    /// facts written at any second, gives the same realizations, income, expenses, open nodes
    /// and diagnostics.
    #[test]
    fn a_separate_fee_is_paid_like_the_events_own(
        ops in history(None, true, true),
        method in method(),
        picks in prop::collection::vec(
            (prop::option::of((0usize..3, 1u64..5_000)), any::<bool>(), 0usize..400),
            40,
        ),
    ) {
        let mut separate = facts(&ops);
        let mut inline = separate.clone();
        for (i, op) in ops.iter().enumerate() {
            let acct = match *op {
                Op::Buy { acct, .. } | Op::Sell { acct, .. } | Op::Swap { acct, .. } => acct,
                _ => continue,
            };
            let (Some((asset, qty)), split, written) = picks[i] else { continue };
            let (asset, qty, part): (AssetId, u64, fn(u64) -> Decimal) = match asset {
                0 => (usd(), qty, cents),
                1 => (xyz(), qty % 5 + 1, whole),
                _ => (abc(), qty % 5 + 1, whole),
            };
            let event = id(format!("f{i:03}"));
            let f = inline.iter_mut().find(|f| f.id == event).expect("the exchange");
            let Body::Exchange(x) = &mut f.body else { unreachable!() };
            x.fee = Some(Amount { asset: asset.clone(), qty: part(qty) });
            let parts = if split && qty > 1 { vec![qty / 2, qty - qty / 2] } else { vec![qty] };
            for (n, q) in parts.into_iter().enumerate() {
                separate.push(Fact {
                    id: id(format!("n{i:03}-{n}")),
                    occurred_at: at(written),
                    source: "test".into(),
                    source_sequence: None,
                    body: Body::Fee {
                        account: account(acct),
                        asset: asset.clone(),
                        qty: part(q),
                        for_event: Some(event.clone()),
                    },
                });
            }
        }
        let (got, want) = (run(method, separate), run(method, inline));
        prop_assert_eq!(got.realizations, want.realizations);
        prop_assert_eq!(got.income, want.income);
        prop_assert_eq!(got.expenses, want.expenses);
        prop_assert_eq!(got.open, want.open);
        prop_assert_eq!(got.diagnostics, want.diagnostics);
    }

    /// Income is an intake at fair value (§9.3): every valued income, its value given by its
    /// own valuation or by a price observed for it (by any observer, written at any second), gives
    /// the same books as an opening balance of the same ID with that basis, and is recognized at
    /// that value, flagged when a user's override gave it.
    #[test]
    fn income_is_an_opening_balance_at_fair_value(
        ops in history(None, true, true),
        method in method(),
        picks in prop::collection::vec((0usize..4, 0usize..400), 40),
    ) {
        let mut earned = facts(&ops);
        let mut opened = earned.clone();
        let mut valued = BTreeMap::new();
        for (i, op) in ops.iter().enumerate() {
            let Op::Earn { acct, units, cents_each: Some(c) } = *op else { continue };
            let event = id(format!("f{i:03}"));
            let (by, written) = picks[i];
            let mut by_user = false;
            if by > 0 {
                // Priced by an observation instead of its own valuation.
                let f = earned.iter_mut().find(|f| f.id == event).expect("the income");
                let Body::Income { valuation, .. } = &mut f.body else { unreachable!() };
                *valuation = None;
                let observer = OBSERVERS[by - 1];
                by_user = observer == Observer::User;
                earned.push(observation(
                    &format!("p{i}"), xyz(), usd(), cents(c), observer, Some(&event), at(written),
                ));
            }
            let f = opened.iter_mut().find(|f| f.id == event).expect("the income");
            f.body = Body::OpeningBalance {
                account: account(acct),
                asset: xyz(),
                qty: whole(units),
                basis: Some(Amount { asset: usd(), qty: cents(units * c) }),
                acquired_at: None,
            };
            valued.insert(event, (BigRational::new((units * c).into(), 100.into()), by_user));
        }
        let (got, want) = (run(method, earned), run(method, opened));
        prop_assert_eq!(got.realizations, want.realizations);
        prop_assert_eq!(got.expenses, want.expenses);
        prop_assert_eq!(got.open, want.open);
        prop_assert_eq!(got.diagnostics, want.diagnostics);
        let mut rest = Vec::new();
        for income in got.income {
            match valued.remove(&income.event) {
                Some((value, by_user)) => {
                    prop_assert_eq!(income.value.map(|v| v.exact), Some(value));
                    prop_assert_eq!(income.override_valued, by_user);
                }
                None => rest.push(income),
            }
        }
        prop_assert!(valued.is_empty(), "not recognized: {:?}", valued);
        prop_assert_eq!(rest, want.income);
    }

    /// An expense is a fee on its own, of its kind (§9.5): every `Expense` written as a `Fee`
    /// naming no event gives the same books, the expenses differing only in kind.
    #[test]
    fn an_expense_is_a_fee_of_its_kind(ops in history(None, true, true), method in method()) {
        let spent = facts(&ops);
        let mut feed = spent.clone();
        let mut kinds = BTreeMap::new();
        for f in &mut feed {
            if let Body::Expense { account, asset, qty, kind } = &f.body {
                kinds.insert(f.id.clone(), *kind);
                f.body = Body::Fee {
                    account: account.clone(),
                    asset: asset.clone(),
                    qty: qty.clone(),
                    for_event: None,
                };
            }
        }
        let (got, mut want) = (run(method, spent), run(method, feed));
        for e in &mut want.expenses {
            if let Some(kind) = kinds.get(&e.event) {
                prop_assert_eq!(e.kind, ExpenseKind::Fee);
                e.kind = *kind;
            }
        }
        prop_assert_eq!(got.realizations, want.realizations);
        prop_assert_eq!(got.income, want.income);
        prop_assert_eq!(got.expenses, want.expenses);
        prop_assert_eq!(got.open, want.open);
        prop_assert_eq!(got.diagnostics, want.diagnostics);
    }

    /// A slash is a disposal for nothing (§9.5): it spends exactly what a dangling transfer out
    /// of the same quantity would (the same open nodes and other diagnostics), and realizes what
    /// left at proceeds 0, a loss of its basis. In the reporting currency it's a fee on its own,
    /// an expense of kind slash.
    #[test]
    fn a_slash_is_a_withdrawal_realized_at_zero(ops in history(None, true, true), method in method()) {
        let slashed = facts(&ops);
        let mut withdrawn = slashed.clone();
        let mut lost = BTreeSet::new();
        let mut reporting = BTreeSet::new();
        for f in &mut withdrawn {
            if let Body::Slash { account, asset, qty } = &f.body {
                let (account, asset, qty) = (account.clone(), asset.clone(), qty.clone());
                if asset == usd() {
                    reporting.insert(f.id.clone());
                    f.body = Body::Fee { account, asset, qty, for_event: None };
                } else {
                    lost.insert(f.id.clone());
                    f.body = Body::TransferOut(Transfer { account, asset, qty });
                }
            }
        }
        // A fee naming a slash is an expense on its own; naming the transfer out, it would join it.
        for f in &mut withdrawn {
            if let Body::Fee { for_event, .. } = &mut f.body
                && for_event.as_ref().is_some_and(|e| lost.contains(e))
            {
                *for_event = None;
            }
        }
        let (got, mut want) = (run(method, slashed), run(method, withdrawn));
        for e in &mut want.expenses {
            if reporting.contains(&e.event) {
                e.kind = ExpenseKind::Slash;
            }
        }
        want.diagnostics.retain(|d| !(d.kind == DiagnosticKind::LeftTracking && lost.contains(&d.at)));
        let (slashes, rest): (Vec<_>, Vec<_>) =
            got.realizations.into_iter().partition(|r| lost.contains(&r.event));
        for r in &slashes {
            prop_assert_eq!(r.proceeds.as_ref().map(|p| p.rounded.clone()), Some(BigInt::from(0)));
            if let (Some(b), Some(g)) = (&r.basis, &r.gain) {
                prop_assert_eq!(g, &-b.rounded.clone());
            }
        }
        prop_assert_eq!(rest, want.realizations);
        prop_assert_eq!(got.expenses, want.expenses);
        prop_assert_eq!(got.open, want.open);
        prop_assert_eq!(got.diagnostics, want.diagnostics);
    }

    /// A fact recorded after a close that would change the closed books is held (§13): computed
    /// as if absent, everywhere, with `held_for_review` at it and nothing else changed.
    #[test]
    fn a_held_fact_is_computed_as_absent(
        ops in history(None, true, true),
        method in method(),
        end in 1usize..420,
        late in prop::collection::vec(any::<bool>(), 120),
    ) {
        let base = facts(&ops);
        let c = closed(&base, end, &late, &[], false);
        let got = run_with(method, c.facts, &c.recorded, None);
        let mut kept: Vec<Fact> = base.into_iter().filter(|f| !c.late.contains(&f.id)).collect();
        kept.push(c.period);
        let want = run(method, kept);
        prop_assert_eq!(got.realizations, want.realizations);
        prop_assert_eq!(got.income, want.income);
        prop_assert_eq!(got.expenses, want.expenses);
        prop_assert_eq!(got.open, want.open);
        let (held, rest): (Vec<_>, Vec<_>) = got
            .diagnostics
            .into_iter()
            .partition(|d| d.kind == DiagnosticKind::HeldForReview);
        prop_assert_eq!(rest, want.diagnostics);
        let held: BTreeSet<FactId> = held.into_iter().map(|d| d.at).collect();
        prop_assert_eq!(held, c.late);
    }

    /// A close's books never change (§13): up to the period's end, any late facts, held or
    /// dismissed in any mix, give exactly the books without them.
    #[test]
    fn closed_books_never_change(
        ops in history(None, true, true),
        method in method(),
        end in 1usize..420,
        late in prop::collection::vec(any::<bool>(), 120),
        dismissed in prop::collection::vec(any::<bool>(), 120),
    ) {
        let base = facts(&ops);
        let c = closed(&base, end, &late, &dismissed, false);
        let before = Some(at(end - 1));
        let got = run_with(method, c.facts, &c.recorded, before.clone());
        let mut kept: Vec<Fact> = base.into_iter().filter(|f| !c.late.contains(&f.id)).collect();
        kept.push(c.period);
        let want = run_with(method, kept, &BTreeMap::new(), before);
        prop_assert_eq!(got.realizations, want.realizations);
        prop_assert_eq!(got.income, want.income);
        prop_assert_eq!(got.expenses, want.expenses);
        prop_assert_eq!(got.open, want.open);
        let rest: Vec<_> = got
            .diagnostics
            .into_iter()
            .filter(|d| d.kind != DiagnosticKind::HeldForReview)
            .collect();
        prop_assert_eq!(rest, want.diagnostics);
    }

    /// Reopening is retracting the close (§13): the books are exactly those of a period never
    /// closed, dismissals and all.
    #[test]
    fn a_reopened_period_was_never_closed(
        (ops, elections) in history(None, true, true)
            .prop_flat_map(|ops| { let n = ops.len(); (Just(ops), elections(n, &METHODS)) }),
        method in method(),
        end in 1usize..420,
        late in prop::collection::vec(any::<bool>(), 120),
        dismissed in prop::collection::vec(any::<bool>(), 120),
    ) {
        let mut base = facts(&ops);
        base.extend(elections);
        let c = closed(&base, end, &late, &dismissed, true);
        let got = run_with(method, c.facts, &c.recorded, None);
        let mut never = base;
        never.push(c.period);
        never.extend(c.dismissals);
        prop_assert_eq!(got, run(method, never));
    }

    /// Resuming equals computing from zero with closes, held and dismissed facts, and elections,
    /// cut anywhere: what's held or carried doesn't depend on where the fold is split.
    #[test]
    fn resume_equals_full_with_closes(
        (ops, elections) in history(None, true, true)
            .prop_flat_map(|ops| { let n = ops.len(); (Just(ops), elections(n, &METHODS)) }),
        method in method(),
        end in 1usize..420,
        late in prop::collection::vec(any::<bool>(), 120),
        dismissed in prop::collection::vec(any::<bool>(), 120),
        cut_picks in prop::collection::vec(any::<prop::sample::Index>(), 1..4),
        minimal in any::<bool>(),
    ) {
        let mut base = facts(&ops);
        base.extend(elections);
        let c = closed(&base, end, &late, &dismissed, false);
        let full = run_with(method, c.facts.clone(), &c.recorded, None);
        let pieces = in_pieces_with(method, &c.facts, &c.recorded, &cuts(&ops, &cut_picks), minimal);
        prop_assert_eq!(pieces, full);
    }

    /// Withdrawing a fact is leaving it out (§3.4): a history with retraction chains, elections
    /// included, gives exactly what the history without the withdrawn facts and the retractions
    /// gives, checkpoint included. Retracting a retraction brings its fact back.
    #[test]
    fn retracting_is_leaving_out(
        (ops, elections, picks) in history(None, true, true).prop_flat_map(|ops| {
            let n = ops.len();
            (Just(ops), elections(n, &METHODS), picks_of_retractions(n))
        }),
        method in method(),
    ) {
        let mut kept = facts(&ops);
        kept.extend(elections);
        let (retracts, withdrawn) = retractions(&kept, &picks);
        let mut all = kept.clone();
        all.extend(retracts);
        kept.retain(|f| !withdrawn.contains(&f.id));
        prop_assert_eq!(run(method, all), run(method, kept));
    }

    /// Resuming equals computing from zero with retractions, written on either side of a cut:
    /// a fact's standing doesn't depend on time.
    #[test]
    fn resume_equals_full_with_retractions(
        (ops, elections, picks) in history(None, true, true).prop_flat_map(|ops| {
            let n = ops.len();
            (Just(ops), elections(n, &METHODS), picks_of_retractions(n))
        }),
        method in method(),
        cut_picks in prop::collection::vec(any::<prop::sample::Index>(), 1..4),
        minimal in any::<bool>(),
    ) {
        let mut all = facts(&ops);
        all.extend(elections);
        let (retracts, _) = retractions(&all, &picks);
        all.extend(retracts);
        let full = run(method, all.clone());
        prop_assert_eq!(in_pieces(method, &all, &cuts(&ops, &cut_picks), minimal), full);
    }

    /// Withdrawing a period makes the elections naming it inert (§8.3): the result is the one
    /// without those elections, plus an invalid_election at each, and nothing else.
    #[test]
    fn a_withdrawn_period_makes_its_elections_inert(
        (ops, elections) in history(None, true, true)
            .prop_flat_map(|ops| { let n = ops.len(); (Just(ops), elections(n, &METHODS)) }),
        method in method(),
        withdraw in prop::collection::vec(any::<bool>(), 8),
    ) {
        let periods: Vec<FactId> = elections
            .iter()
            .filter(|f| matches!(f.body, Body::PeriodDefinition { .. }))
            .map(|f| f.id.clone())
            .collect();
        let gone: BTreeSet<&FactId> =
            periods.iter().zip(&withdraw).filter(|(_, w)| **w).map(|(p, _)| p).collect();
        let inert: BTreeSet<FactId> = elections
            .iter()
            .filter(|f| matches!(&f.body, Body::MethodElection { from_period, .. } if gone.contains(from_period)))
            .map(|f| f.id.clone())
            .collect();
        let mut all = facts(&ops);
        all.extend(elections.iter().cloned());
        for (n, p) in gone.iter().enumerate() {
            all.push(retract(&format!("r{n}"), p, at(0)));
        }
        let mut without = facts(&ops);
        without.extend(elections.iter().filter(|f| !inert.contains(&f.id) && !gone.contains(&f.id)).cloned());
        let got = run(method, all);
        let want = run(method, without);
        let (flagged, rest): (Vec<_>, Vec<_>) = got
            .diagnostics
            .iter()
            .cloned()
            .partition(|d| d.kind == DiagnosticKind::InvalidElection);
        prop_assert_eq!(flagged.iter().map(|d| d.at.clone()).collect::<BTreeSet<_>>(), inert);
        prop_assert_eq!(rest, want.diagnostics);
        prop_assert_eq!(got.realizations, want.realizations);
        prop_assert_eq!(got.open, want.open);
    }

    /// Changing method conserves quantity and cost (§8.3): every lot-based ↔ AVG conversion keeps
    /// what each origin holds in each scope, and each scope's total cost, exactly.
    #[test]
    fn an_election_converts_exactly(
        ops in history(None, true, true),
        method in method(),
        to in method(),
        when in any::<prop::sample::Index>(),
        acct in prop::option::of(0usize..2),
        usd_asset in prop::option::of(any::<bool>()),
    ) {
        let instant = half_after(when.index(ops.len() * 10 + 10));
        let period = Fact {
            id: id("p".into()),
            occurred_at: at(0),
            source: "test".into(),
            source_sequence: None,
            body: Body::PeriodDefinition {
                start: instant.clone(),
                end: half_after(ops.len() * 10 + 20),
                kind: PeriodKind::Fiscal,
            },
        };
        let checkpoint_at = |with_election: bool| {
            let mut all = facts(&ops);
            all.push(period.clone());
            if with_election {
                all.push(election(0, acct, usd_asset, to, id("p".into()), at(0)));
            }
            let mut req = request(method, all);
            req.as_of = Some(instant.clone());
            compute(&req).expect("valid").checkpoint
        };
        prop_assert_eq!(holdings(&checkpoint_at(true)), holdings(&checkpoint_at(false)));
    }

    /// An election of the method already in force changes no output.
    #[test]
    fn electing_the_method_in_force_changes_nothing(
        ops in history(None, true, true),
        method in method(),
        when in any::<prop::sample::Index>(),
    ) {
        let start = when.index(ops.len() * 10 + 10);
        let mut all = facts(&ops);
        all.push(Fact {
            id: id("p".into()),
            occurred_at: at(0),
            source: "test".into(),
            source_sequence: None,
            body: Body::PeriodDefinition {
                start: at(start),
                end: at(start + 1),
                kind: PeriodKind::Fiscal,
            },
        });
        all.push(election(0, None, None, method, id("p".into()), at(0)));
        let with = run(method, all);
        let without = run(method, facts(&ops));
        prop_assert_eq!(
            (with.realizations, with.open, with.diagnostics),
            (without.realizations, without.open, without.diagnostics)
        );
    }

    /// Conservation holds across method changes: quantity per scope, and with every cost known,
    /// open plus realized cost equals what came in.
    #[test]
    fn conservation_holds_across_elections(
        (ops, elections) in history(None, false, true)
            .prop_map(feasible)
            .prop_flat_map(|ops| { let n = ops.len(); (Just(ops), elections(n, &AUTOMATIC)) }),
        method in automatic(),
    ) {
        let mut all = facts(&ops);
        all.extend(elections);
        let result = run(method, all);
        prop_assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
        let mut open: BTreeMap<Scope, i128> = BTreeMap::new();
        for o in &result.open {
            *open.entry(o.scope.clone()).or_default() += i128::try_from(&o.qty).unwrap();
        }
        for (scope, expected) in balances(&ops) {
            prop_assert_eq!(open.get(&scope).copied().unwrap_or(0), expected, "{:?}", scope);
        }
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
        let expensed: BigRational =
            result.expenses.iter().map(|e| e.cost.clone().unwrap().exact).sum();
        prop_assert_eq!(open + realized + expensed, came_in);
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

    /// HIFO blocks only after something made a non-reporting cost unknown: an unknown basis, a
    /// shortfall, or a swap with no price (raised at its give side).
    #[test]
    fn hifo_blocks_only_after_an_unknown_cost(ops in history(None, true, true)) {
        let result = run(Method::Hifo, facts(&ops));
        let first_block = result
            .diagnostics
            .iter()
            .position(|d| d.kind == DiagnosticKind::HifoUnknownBasis);
        if let Some(at) = first_block {
            let cause = result.diagnostics[..at].iter().any(|d| {
                matches!(
                    d.kind,
                    DiagnosticKind::UnknownBasis
                        | DiagnosticKind::Shortfall
                        | DiagnosticKind::MissingPrice
                ) && d.scope.as_ref().is_some_and(|s| s.asset != usd())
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

/// Withdrawn facts aren't checked (§3.4), so a fact the engine refuses is corrected by withdrawing
/// it; and a withdrawn retraction may name anything.
#[test]
fn a_withdrawn_fact_is_never_checked() {
    let bad = Fact {
        id: id("bad".into()),
        occurred_at: at(0),
        source: "test".into(),
        source_sequence: None,
        body: Body::TransferIn(Transfer {
            account: account(0),
            asset: AssetId::new("NOPE").unwrap(),
            qty: whole(1),
        }),
    };
    assert!(compute(&request(Method::Fifo, vec![bad.clone()])).is_err());
    let fixed = vec![bad, retract("r", &id("bad".into()), at(5))];
    assert_eq!(run(Method::Fifo, fixed), run(Method::Fifo, vec![]));
    let typo = retract("r1", &id("nowhere".into()), at(5));
    assert!(compute(&request(Method::Fifo, vec![typo.clone()])).is_err());
    let undone = vec![typo, retract("r2", &id("r1".into()), at(6))];
    assert_eq!(run(Method::Fifo, undone), run(Method::Fifo, vec![]));
}

#[test]
fn retractions_naming_each_other_are_refused() {
    let a = retract("a", &id("b".into()), at(0));
    let b = retract("b", &id("a".into()), at(0));
    let refused = compute(&request(Method::Fifo, vec![a.clone(), b.clone()])).unwrap_err();
    assert_eq!(refused.len(), 2);
    let own = retract("c", &id("c".into()), at(0));
    assert_eq!(
        compute(&request(Method::Fifo, vec![own]))
            .unwrap_err()
            .len(),
        1
    );
    // A counting retraction from outside decides the cycle: a is withdrawn, so b counts.
    let outside = retract("o", &id("a".into()), at(0));
    assert!(compute(&request(Method::Fifo, vec![a, b, outside])).is_ok());
}

#[test]
fn a_price_of_an_asset_in_itself_is_refused() {
    let p = observation("p", xyz(), xyz(), whole(2), Observer::Oracle, None, at(0));
    let refused = compute(&request(Method::Fifo, vec![p])).expect_err("refused");
    assert_eq!(refused.len(), 1);
    assert!(
        refused[0].message.contains("another asset"),
        "{:?}",
        refused
    );
}

#[test]
fn an_opening_balance_cant_be_acquired_after_it_holds() {
    let open = |acquired| Fact {
        id: id("o".into()),
        occurred_at: at(10),
        source: "test".into(),
        source_sequence: None,
        body: Body::OpeningBalance {
            account: account(0),
            asset: xyz(),
            qty: whole(1),
            basis: None,
            acquired_at: Some(at(acquired)),
        },
    };
    assert!(compute(&request(Method::Fifo, vec![open(10)])).is_ok());
    assert_eq!(
        compute(&request(Method::Fifo, vec![open(11)]))
            .unwrap_err()
            .len(),
        1
    );
}

/// A close freezes the books up to a fiscal period's end, judged by `recorded_at` (§13): a close
/// naming anything but a fiscal period, a period closed twice, a dismissal naming no fact, and
/// any fact without `recorded_at` once a period is closed are refused.
#[test]
fn closes_that_cant_be_judged_are_refused() {
    let period = |name: &str, kind| Fact {
        id: id(name.into()),
        occurred_at: at(0),
        source: "test".into(),
        source_sequence: None,
        body: Body::PeriodDefinition {
            start: at(0),
            end: at(100),
            kind,
        },
    };
    let close = |name: &str, period: &str| Fact {
        id: id(name.into()),
        occurred_at: at(200),
        source: "test".into(),
        source_sequence: None,
        body: Body::PeriodClose {
            period: id(period.into()),
        },
    };
    let dismiss = |name: &str, target: &str| Fact {
        id: id(name.into()),
        occurred_at: at(300),
        source: "test".into(),
        source_sequence: None,
        body: Body::Dismiss {
            fact: id(target.into()),
            reason: "test".into(),
        },
    };
    let all_recorded = |facts: &[Fact]| -> BTreeMap<FactId, Timestamp> {
        facts.iter().map(|f| (f.id.clone(), at(500))).collect()
    };
    let refused = |facts: Vec<Fact>, recorded: BTreeMap<FactId, Timestamp>| {
        let mut req = request(Method::Fifo, facts);
        req.recorded_at = with_infos(recorded);
        compute(&req).unwrap_err()
    };
    let custom = vec![period("p", PeriodKind::Custom), close("c", "p")];
    assert_eq!(
        refused(custom.clone(), all_recorded(&custom))[0].message,
        "a close must name a fiscal period"
    );
    let twice = vec![
        period("p", PeriodKind::Fiscal),
        close("c", "p"),
        close("c2", "p"),
    ];
    assert_eq!(
        refused(twice.clone(), all_recorded(&twice))[0].message,
        "the period is closed twice"
    );
    let nowhere = vec![close("c", "p")];
    assert_eq!(
        refused(nowhere.clone(), all_recorded(&nowhere))[0].message,
        "p isn't a period"
    );
    let stray = vec![
        period("p", PeriodKind::Fiscal),
        close("c", "p"),
        dismiss("d", "x"),
    ];
    assert_eq!(
        refused(stray.clone(), all_recorded(&stray))[0].message,
        "x isn't a fact"
    );
    let unrecorded = vec![period("p", PeriodKind::Fiscal), close("c", "p")];
    let errors = refused(unrecorded, BTreeMap::new());
    assert_eq!(errors.len(), 2 + infos().len());
    assert!(
        errors
            .iter()
            .all(|e| e.message == "no recorded_at, and a period is closed")
    );
    // A withdrawn period: the close is inert, an invalid_close in the fold, and nothing else.
    let mut facts = vec![period("p", PeriodKind::Fiscal), close("c", "p")];
    facts.push(retract("r", &id("p".into()), at(400)));
    let mut req = request(Method::Fifo, facts.clone());
    req.recorded_at = with_infos(all_recorded(&facts));
    let result = compute(&req).expect("an inert close is valid");
    assert_eq!(
        result
            .diagnostics
            .iter()
            .map(|d| d.kind)
            .collect::<Vec<_>>(),
        [DiagnosticKind::InvalidClose]
    );
}

/// A reporting currency and a filing election take effect from a fiscal period (§10): naming a
/// custom period or no period, a currency without a scale, two switches at one instant or two
/// filing elections for one period make the input refused. One naming a withdrawn period is
/// inert, with `invalid_election`.
#[test]
fn elections_that_cant_take_effect_are_refused() {
    let period = |name: &str, start: usize, kind| Fact {
        id: id(name.into()),
        occurred_at: at(0),
        source: "test".into(),
        source_sequence: None,
        body: Body::PeriodDefinition {
            start: at(start),
            end: at(start + 10),
            kind,
        },
    };
    let filing = |name: &str, regime: &str, period: &str| Fact {
        id: id(name.into()),
        occurred_at: at(0),
        source: "test".into(),
        source_sequence: None,
        body: Body::FilingElection {
            regime: regime.into(),
            period: id(period.into()),
        },
    };
    let refused = |facts: Vec<Fact>| match compute(&request(Method::Fifo, facts)) {
        Ok(_) => panic!("accepted"),
        Err(errors) => errors.into_iter().map(|e| e.message).collect::<Vec<_>>(),
    };
    let fiscal = period("p", 0, PeriodKind::Fiscal);
    let custom = period("q", 0, PeriodKind::Custom);
    assert!(
        compute(&request(
            Method::Fifo,
            vec![fiscal.clone(), switch_to("c", xyz(), "p", at(0))]
        ))
        .is_ok()
    );
    assert_eq!(
        refused(vec![custom.clone(), switch_to("c", xyz(), "q", at(0))]),
        ["an election must name a fiscal period"]
    );
    assert_eq!(
        refused(vec![switch_to("c", xyz(), "p", at(0))]),
        ["p isn't a period"]
    );
    let eur = AssetId::new("EUR").unwrap();
    assert_eq!(
        refused(vec![fiscal.clone(), switch_to("c", eur, "p", at(0))]),
        ["unknown asset EUR"]
    );
    // Two at one instant, even from two periods (one fiscal period starting there and one
    // overlapping it are both fiscal): the currency would be nobody's choice.
    let same_start = period("p2", 0, PeriodKind::Fiscal);
    assert_eq!(
        refused(vec![
            fiscal.clone(),
            same_start,
            switch_to("c", xyz(), "p", at(0)),
            switch_to("d", abc(), "p2", at(0)),
        ]),
        ["two reporting currencies take effect at one time"]
    );
    assert!(
        compute(&request(
            Method::Fifo,
            vec![fiscal.clone(), filing("g", "neutral", "p")]
        ))
        .is_ok()
    );
    assert_eq!(
        refused(vec![custom, filing("g", "neutral", "q")]),
        ["an election must name a fiscal period"]
    );
    assert_eq!(
        refused(vec![
            fiscal.clone(),
            filing("g", "neutral", "p"),
            filing("h", "other@1", "p")
        ]),
        ["a period has two filing elections"]
    );
    // A withdrawn period: both elections inert, each with invalid_election at its own time.
    let result = compute(&request(
        Method::Fifo,
        vec![
            fiscal,
            switch_to("c", xyz(), "p", at(5)),
            filing("g", "neutral", "p"),
            retract("r", &id("p".into()), at(1)),
        ],
    ))
    .expect("valid");
    let invalid: Vec<_> = result
        .diagnostics
        .iter()
        .map(|d| (d.kind, d.at.as_str().to_owned()))
        .collect();
    assert_eq!(
        invalid,
        [
            (DiagnosticKind::InvalidElection, "g".to_owned()),
            (DiagnosticKind::InvalidElection, "c".to_owned())
        ]
    );
    assert_eq!(result.checkpoint.currency, usd());
    assert!(result.filing.is_empty());
}

/// A reorganization that can't divide its basis exactly, or names an asset twice, is refused
/// (§9.7).
#[test]
fn reorganizations_that_cant_divide_are_refused() {
    let issued = |asset: AssetId, fraction: Option<&str>| zeretra_cost_basis_core::Issued {
        asset,
        ratio: Decimal::parse("1").unwrap(),
        basis_fraction: fraction.map(|f| Decimal::parse_value(f).unwrap()),
    };
    let reorg = |outputs, cash| Fact {
        id: id("g".into()),
        occurred_at: at(0),
        source: "test".into(),
        source_sequence: None,
        body: Body::Reorganization {
            from: xyz(),
            outputs,
            cash,
        },
    };
    let result = |outputs, cash| {
        compute(&request(Method::Fifo, vec![reorg(outputs, cash)]))
            .map(|_| ())
            .map_err(|errors| errors.into_iter().map(|e| e.message).collect::<Vec<_>>())
    };
    assert_eq!(
        result(
            vec![issued(xyz(), None), issued(abc(), None)],
            Some(issued(usd(), None))
        ),
        Ok(())
    );
    assert_eq!(
        result(
            vec![issued(xyz(), Some("0.7")), issued(abc(), Some("0.3"))],
            Some(issued(usd(), Some("0")))
        ),
        Ok(())
    );
    assert_eq!(
        result(
            vec![issued(xyz(), Some("0.7")), issued(abc(), Some("0.2"))],
            None
        ),
        Err(vec!["basis fractions must sum to exactly 1".into()])
    );
    assert_eq!(
        result(
            vec![issued(xyz(), Some("0.7")), issued(abc(), Some("0.3"))],
            Some(issued(usd(), None))
        ),
        Err(vec![
            "basis fractions are given for every output and the cash, or for none".into()
        ])
    );
    assert_eq!(
        result(vec![issued(abc(), None), issued(abc(), None)], None),
        Err(vec!["a reorganization issues each asset once".into()])
    );
    assert_eq!(
        result(vec![issued(abc(), None)], Some(issued(xyz(), None))),
        Err(vec![
            "cash must be another asset than the one reorganized".into()
        ])
    );
}

/// Every asset's info, with `target` at `scale` under the ID `named`.
fn infos_with(target: &AssetId, scale: u32, named: &str) -> Vec<Fact> {
    let mut out = infos();
    for f in &mut out {
        if let Body::AssetInfo {
            asset, scale: s, ..
        } = &mut f.body
            && asset == target
        {
            *s = scale;
            f.id = id(named.into());
        }
    }
    out
}

fn infos_with_xyz(scale: u32, named: &str) -> Vec<Fact> {
    infos_with(&xyz(), scale, named)
}

/// An account's info: its kind and group.
fn account_info(i: usize, kind: zeretra_cost_basis_core::AccountKind, group: Option<&str>) -> Fact {
    Fact {
        id: id(format!("account-{i}")),
        occurred_at: at(0),
        source: "test".into(),
        source_sequence: None,
        body: Body::AccountInfo {
            account: account(i),
            kind,
            group: group.map(|g| zeretra_cost_basis_core::GroupId::new(g).unwrap()),
        },
    }
}

/// A correction of `asset`'s scale: two more decimals (XYZ to 2, USD to 4). `rx` retracts its
/// info, and `asset-<asset>-2` is the new one, both written at second 2000.
fn scale_correction(asset: &AssetId) -> Vec<Fact> {
    let named = format!("asset-{asset}-2");
    let scale = if *asset == usd() { 4 } else { 2 };
    let mut new = infos_with(asset, scale, &named)
        .into_iter()
        .find(|f| f.id.as_str() == named)
        .expect("the asset's info");
    new.occurred_at = at(2000);
    vec![retract("rx", &id(format!("asset-{asset}")), at(2000)), new]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// An info holds for the whole history (§5, §6): whenever it was written, even after every
    /// fact or after `as_of`, the result is the same; and an account's kind and group change no
    /// number, since every kind folds as spot.
    #[test]
    fn infos_hold_for_the_whole_history(
        ops in history(None, true, true),
        method in method(),
        written in 0usize..2000,
        kinds in prop::collection::vec((0usize..3, prop::option::of(0usize..2)), 2),
        as_of in prop::option::of(0usize..420),
    ) {
        use zeretra_cost_basis_core::AccountKind;
        let mut moved = facts(&ops);
        for mut info in infos() {
            info.occurred_at = at(written);
            moved.push(info);
        }
        for (i, (kind, group)) in kinds.into_iter().enumerate() {
            let kind = [AccountKind::Spot, AccountKind::Margin, AccountKind::Futures][kind];
            let group = group.map(|g| format!("group-{g}"));
            moved.push(account_info(i, kind, group.as_deref()));
        }
        let as_of = as_of.map(at);
        prop_assert_eq!(
            run_with(method, moved, &BTreeMap::new(), as_of.clone()),
            run_with(method, facts(&ops), &BTreeMap::new(), as_of)
        );
    }

    /// A scale correction recorded after a close is late when the asset was used before the
    /// closed period's end (§13): the new info and the retraction of the old one are both held,
    /// and the old scale stays. Otherwise the correction applies, to the whole history.
    #[test]
    fn a_late_scale_correction_is_held(
        ops in history(None, true, true),
        method in method(),
        end in 1usize..420,
        late in prop::collection::vec(any::<bool>(), 120),
        written_late in any::<bool>(),
        of_usd in any::<bool>(),
        picks in prop::collection::vec(any::<bool>(), 40),
    ) {
        let target = if of_usd { usd() } else { xyz() };
        let base = facts(&ops);
        let c = closed(&base, end, &late, &[], false);
        // Some facts name the target by an old name, read as it: the scale is the target's,
        // used from the first use of either.
        let mut all = renamed(&c.facts, &picks, &target, &old_name(&target));
        let alias = alias_fact("a1", &old_name(&target), &target, at(0));
        all.push(alias.clone());
        all.extend(infos());
        all.extend(scale_correction(&target));
        let mut recorded = c.recorded.clone();
        recorded.insert(alias.id, at(500));
        for f in scale_correction(&target) {
            recorded.insert(f.id, at(if written_late { 2000 } else { 500 }));
        }
        // An account's info changes no number, so it's never held, whenever it's recorded.
        let margin = account_info(0, zeretra_cost_basis_core::AccountKind::Margin, Some("g"));
        recorded.insert(margin.id.clone(), at(2000));
        all.push(margin);
        let got = run_with(method, all, &recorded, None);
        // The reporting currency is used by every fact that names an asset.
        let used = base.iter().any(|f| {
            !c.late.contains(&f.id)
                && f.occurred_at < at(end)
                && (if of_usd { !f.assets().is_empty() } else { f.assets().contains(&&xyz()) })
        });
        if written_late && used {
            let mut kept: Vec<Fact> =
                base.into_iter().filter(|f| !c.late.contains(&f.id)).collect();
            kept.push(c.period);
            let want = run(method, kept);
            prop_assert_eq!(got.realizations, want.realizations);
            prop_assert_eq!(got.income, want.income);
            prop_assert_eq!(got.expenses, want.expenses);
            prop_assert_eq!(got.open, want.open);
            prop_assert_eq!(got.scales, want.scales);
            let (held, rest): (Vec<_>, Vec<_>) = got
                .diagnostics
                .into_iter()
                .partition(|d| d.kind == DiagnosticKind::HeldForReview);
            prop_assert_eq!(rest, want.diagnostics);
            let held: BTreeSet<FactId> = held.into_iter().map(|d| d.at).collect();
            let mut expected = c.late.clone();
            expected.extend(scale_correction(&target).into_iter().map(|f| f.id));
            prop_assert_eq!(held, expected);
        } else {
            let mut corrected = c.facts.clone();
            let named = format!("asset-{target}");
            let scale = if of_usd { 4 } else { 2 };
            corrected.extend(infos_with(&target, scale, &named));
            let want = run_with(method, corrected, &c.recorded, None);
            prop_assert_eq!(got.scales.get(&target), Some(&scale));
            prop_assert_eq!(without_names(got), without_names(want));
        }
    }

    /// Resuming equals computing from zero with a scale correction, held or not, cut anywhere:
    /// the checkpoint carries each asset's first use, so a resume judges the correction alike.
    #[test]
    fn resume_equals_full_with_a_scale_correction(
        ops in history(None, true, true),
        method in method(),
        end in 1usize..420,
        late in prop::collection::vec(any::<bool>(), 120),
        dismissed in prop::collection::vec(any::<bool>(), 120),
        written_late in any::<bool>(),
        dismiss_it in any::<bool>(),
        of_usd in any::<bool>(),
        cut_picks in prop::collection::vec(any::<prop::sample::Index>(), 1..4),
        minimal in any::<bool>(),
        picks in prop::collection::vec(any::<bool>(), 40),
    ) {
        let target = if of_usd { usd() } else { xyz() };
        let base = facts(&ops);
        let c = closed(&base, end, &late, &dismissed, false);
        let mut all = renamed(&c.facts, &picks, &target, &old_name(&target));
        let alias = alias_fact("a1", &old_name(&target), &target, at(0));
        all.push(alias.clone());
        all.extend(infos());
        all.extend(scale_correction(&target));
        let mut recorded = c.recorded.clone();
        recorded.insert(alias.id, at(500));
        for f in scale_correction(&target) {
            recorded.insert(f.id, at(if written_late { 2000 } else { 500 }));
        }
        if dismiss_it {
            // Dismissing both keeps the old scale for good.
            for (n, f) in scale_correction(&target).into_iter().enumerate() {
                let d = Fact {
                    id: id(format!("dx{n}")),
                    occurred_at: at(0),
                    source: "test".into(),
                    source_sequence: None,
                    body: Body::Dismiss { fact: f.id, reason: "test".into() },
                };
                recorded.insert(d.id.clone(), at(3000));
                all.push(d);
            }
        }
        let full = run_with(method, all.clone(), &recorded, None);
        let pieces = in_pieces_with(method, &all, &recorded, &cuts(&ops, &cut_picks), minimal);
        prop_assert_eq!(pieces, full);
    }
}

/// Every asset needs exactly one info, the reporting currency included, and every account at
/// most one (§5, §6); a checkpoint resumes only at the scales it was computed with.
#[test]
fn infos_are_checked() {
    use zeretra_cost_basis_core::AccountKind;
    let messages = |facts: Vec<Fact>| -> Vec<String> {
        compute(&request(Method::Fifo, facts))
            .unwrap_err()
            .into_iter()
            .map(|e| e.message)
            .collect()
    };
    let buy = Fact {
        id: id("f1".into()),
        occurred_at: at(10),
        source: "test".into(),
        source_sequence: None,
        body: Body::Exchange(Exchange {
            account: account(0),
            give: Amount {
                asset: usd(),
                qty: cents(100),
            },
            get: Amount {
                asset: xyz(),
                qty: whole(1),
            },
            fee: None,
            valuation: None,
            kind: ExchangeKind::Trade,
        }),
    };
    let mut twice = infos();
    twice.extend(
        infos_with_xyz(0, "asset-XYZ-again")
            .into_iter()
            .filter(|f| f.id.as_str() == "asset-XYZ-again"),
    );
    twice.push(buy.clone());
    assert_eq!(messages(twice), ["XYZ has two asset infos"]);
    let without_usd: Vec<Fact> = infos()
        .into_iter()
        .filter(|f| f.id.as_str() != "asset-USD")
        .collect();
    assert_eq!(
        messages(without_usd.clone()),
        ["the reporting currency has no asset info"]
    );
    let mut unknown = without_usd;
    unknown.push(buy.clone());
    assert_eq!(
        messages(unknown),
        [
            "the reporting currency has no asset info",
            "unknown asset USD"
        ]
    );
    let accounts = vec![
        buy.clone(),
        account_info(0, AccountKind::Spot, None),
        Fact {
            id: id("account-0-again".into()),
            ..account_info(0, AccountKind::Margin, Some("g"))
        },
    ];
    assert_eq!(messages(accounts), ["acct-0 has two account infos"]);
    // A withdrawn info doesn't count: retracting and replacing it is the correction.
    let mut corrected = vec![buy.clone()];
    corrected.extend(infos());
    corrected.extend(scale_correction(&xyz()));
    let result = compute(&request(Method::Fifo, corrected.clone())).expect("a correction");
    assert_eq!(result.scales[&xyz()], 2);
    // A checkpoint computed at XYZ's old scale can't resume at the new one: recompute from zero.
    let mut first = vec![buy];
    first.extend(infos());
    // A checkpoint lists only what was used by its cut: nothing before the buy at second 10.
    let mut early = first.clone();
    early.push(second("p", at(0), at(1))); // folded at second 0: the cut
    let mut early = request(Method::Fifo, early);
    early.as_of = Some(at(5));
    let early = compute(&early).expect("valid").checkpoint;
    assert_eq!(early.cut, Some(at(0)));
    assert!(early.assets.is_empty());
    let prefix = compute(&request(Method::Fifo, first)).expect("valid");
    let mut resumed = request(Method::Fifo, corrected);
    resumed.checkpoint = Some(prefix.checkpoint);
    let refused: Vec<String> = compute(&resumed)
        .unwrap_err()
        .into_iter()
        .map(|e| e.message)
        .collect();
    assert_eq!(refused, ["the checkpoint holds XYZ at another scale"]);
}

/// The name an alias reads as `target`: `XYZ-old` or `USD-old`.
fn old_name(target: &AssetId) -> AssetId {
    AssetId::new(format!("{target}-old")).unwrap()
}

/// `facts` with every `from` named by those picked renamed to `to`.
fn renamed(facts: &[Fact], picks: &[bool], from: &AssetId, to: &AssetId) -> Vec<Fact> {
    facts
        .iter()
        .enumerate()
        .map(|(i, f)| {
            let mut f = f.clone();
            if picks.get(i).copied().unwrap_or(false) {
                for asset in f.assets_mut() {
                    if asset == from {
                        *asset = to.clone();
                    }
                }
            }
            f
        })
        .collect()
}

fn alias_fact(name: &str, asset: &AssetId, of: &AssetId, written: Timestamp) -> Fact {
    Fact {
        id: id(name.into()),
        occurred_at: written,
        source: "test".into(),
        source_sequence: None,
        body: Body::AssetAlias {
            asset: asset.clone(),
            alias_of: of.clone(),
        },
    }
}

/// `target`'s old name's own info, at `scale`: needed when no alias reads it as `target`.
fn old_info(target: &AssetId, scale: u32) -> Fact {
    Fact {
        id: id(format!("asset-{target}-old")),
        occurred_at: at(0),
        source: "test".into(),
        source_sequence: None,
        body: Body::AssetInfo {
            asset: old_name(target),
            scale,
            attributes: BTreeMap::new(),
        },
    }
}

/// A result without what only names differ in: the aliases applied, and the checkpoint's assets
/// (listed by the names the facts used).
fn without_names(mut r: ComputeResult) -> ComputeResult {
    r.aliases.clear();
    r.checkpoint.assets.clear();
    r
}

/// The scale `infos()` gives `target`.
fn scale_of(target: &AssetId) -> u32 {
    if *target == usd() { 2 } else { 0 }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// An alias makes two names one asset for the whole history (§5): facts naming the old name
    /// are computed exactly as if they named the target, through a chain or not, the reporting
    /// currency's name included, whenever the alias was written, and with any info of the old
    /// name's own (never read). The result lists the aliases applied.
    #[test]
    fn an_alias_is_one_name(
        ops in history(None, true, true),
        method in method(),
        picks in prop::collection::vec(any::<bool>(), 40),
        of_usd in any::<bool>(),
        chain in any::<bool>(),
        book_old in any::<bool>(),
        own_scale in prop::option::of(0u32..5),
        written in 0usize..2000,
        as_of in prop::option::of(0usize..420),
    ) {
        let target = if of_usd { usd() } else { xyz() };
        let old = old_name(&target);
        let mut aliased = renamed(&facts(&ops), &picks, &target, &old);
        let mut want_aliases = BTreeMap::from([(old.clone(), target.clone())]);
        if chain {
            let mid = AssetId::new(format!("{target}-mid")).unwrap();
            aliased.push(alias_fact("a1", &old, &mid, at(written)));
            aliased.push(alias_fact("a2", &mid, &target, at(written)));
            want_aliases.insert(mid, target.clone());
        } else {
            aliased.push(alias_fact("a1", &old, &target, at(written)));
        }
        if let Some(scale) = own_scale {
            aliased.push(old_info(&target, scale));
        }
        let mut req = request(method, aliased);
        if of_usd && book_old {
            req.book.reporting_currency = old.clone();
        }
        req.as_of = as_of.map(at);
        let mut got = compute(&req).expect("valid");
        let want = run_with(method, facts(&ops), &BTreeMap::new(), as_of.map(at));
        // The checkpoint keeps the book as given: only resumed under the same name.
        got.checkpoint.book = want.checkpoint.book.clone();
        prop_assert_eq!(&got.aliases, &want_aliases);
        prop_assert!(got.scales.keys().all(|a| !want_aliases.contains_key(a)));
        prop_assert_eq!(without_names(got), without_names(want));
    }

    /// An alias recorded after a close is late when either name was used before the closed
    /// period's end (§13): it's held, and the two names stay two assets. Otherwise it applies to
    /// the whole history.
    #[test]
    fn a_late_alias_is_held(
        ops in history(None, true, true),
        method in method(),
        end in 1usize..420,
        late in prop::collection::vec(any::<bool>(), 120),
        picks in prop::collection::vec(any::<bool>(), 40),
        written_late in any::<bool>(),
        of_usd in any::<bool>(),
        book_old in any::<bool>(),
    ) {
        let target = if of_usd { usd() } else { xyz() };
        let old = old_name(&target);
        let base = facts(&ops);
        let c = closed(&base, end, &late, &[], false);
        // The book may name its currency by the old name: still used by every fact.
        let run_as = |facts: Vec<Fact>, recorded: &BTreeMap<FactId, Timestamp>| {
            let mut req = request(method, facts);
            req.recorded_at = with_infos(recorded.clone());
            if of_usd && book_old {
                req.book.reporting_currency = old_name(&usd());
            }
            compute(&req).expect("generated input is valid")
        };
        let named = renamed(&c.facts, &picks, &target, &old);
        let alias = alias_fact("a1", &old, &target, at(2000));
        let info = old_info(&target, scale_of(&target));
        let mut all = named.clone();
        all.extend([alias.clone(), info.clone()]);
        let mut recorded = c.recorded.clone();
        recorded.insert(alias.id.clone(), at(if written_late { 2000 } else { 500 }));
        recorded.insert(info.id.clone(), at(500));
        let mut got = run_as(all, &recorded);
        // Either name: the alias would merge them. The reporting currency is used by every fact
        // that names an asset.
        let used = base.iter().any(|f| {
            !c.late.contains(&f.id)
                && f.occurred_at < at(end)
                && (if of_usd { !f.assets().is_empty() } else { f.assets().contains(&&xyz()) })
        });
        if written_late && used {
            let mut apart = named;
            apart.push(info);
            let mut want = run_as(apart, &recorded);
            prop_assert!(got.aliases.is_empty());
            let held = |d: &zeretra_cost_basis_core::Diagnostic| {
                d.kind == DiagnosticKind::HeldForReview && d.at == alias.id
            };
            prop_assert_eq!(got.diagnostics.iter().filter(|d| held(d)).count(), 1);
            got.diagnostics.retain(|d| !held(d));
            want.diagnostics.retain(|d| !held(d));
            // Reached to be held, the alias moves the cut: the checkpoint is resume's to check.
            got.checkpoint = want.checkpoint.clone();
            prop_assert_eq!(got, want);
        } else {
            let want = run_with(method, c.facts.clone(), &c.recorded, None);
            got.checkpoint.book = want.checkpoint.book.clone();
            prop_assert_eq!(&got.aliases, &BTreeMap::from([(old, target)]));
            prop_assert_eq!(without_names(got), without_names(want));
        }
    }

    /// Resuming equals computing from zero with an alias, applied, held or dismissed, cut
    /// anywhere: the checkpoint records each name's first use and what it was read as.
    #[test]
    fn resume_equals_full_with_an_alias(
        ops in history(None, true, true),
        method in method(),
        end in 1usize..420,
        late in prop::collection::vec(any::<bool>(), 120),
        dismissed in prop::collection::vec(any::<bool>(), 120),
        picks in prop::collection::vec(any::<bool>(), 40),
        written_late in any::<bool>(),
        dismiss_it in any::<bool>(),
        of_usd in any::<bool>(),
        written in 0usize..2000,
        cut_picks in prop::collection::vec(any::<prop::sample::Index>(), 1..4),
        minimal in any::<bool>(),
    ) {
        let target = if of_usd { usd() } else { xyz() };
        let old = old_name(&target);
        let base = facts(&ops);
        let c = closed(&base, end, &late, &dismissed, false);
        let mut all = renamed(&c.facts, &picks, &target, &old);
        let alias = alias_fact("a1", &old, &target, at(written));
        let info = old_info(&target, scale_of(&target));
        let mut recorded = c.recorded.clone();
        recorded.insert(alias.id.clone(), at(if written_late { 2000 } else { 500 }));
        recorded.insert(info.id.clone(), at(500));
        if dismiss_it {
            let d = Fact {
                id: id("da".into()),
                occurred_at: at(0),
                source: "test".into(),
                source_sequence: None,
                body: Body::Dismiss { fact: alias.id.clone(), reason: "test".into() },
            };
            recorded.insert(d.id.clone(), at(3000));
            all.push(d);
        }
        all.extend([alias, info]);
        let full = run_with(method, all.clone(), &recorded, None);
        let pieces = in_pieces_with(method, &all, &recorded, &cuts(&ops, &cut_picks), minimal);
        prop_assert_eq!(pieces, full);
    }
}

/// An alias names another asset that has an info, once per aliased asset and without a cycle;
/// a fact that names one asset twice once aliases are applied is refused like any other; and a
/// checkpoint resumes only under the aliases it was computed with.
#[test]
fn aliases_are_checked() {
    let messages = |req: &ComputeRequest| -> Vec<String> {
        compute(req)
            .unwrap_err()
            .into_iter()
            .map(|e| e.message)
            .collect()
    };
    let with = |facts: Vec<Fact>| request(Method::Fifo, facts);
    let a = |s: &str| AssetId::new(s).unwrap();
    let old = old_name(&xyz());
    let to_xyz = alias_fact("a1", &old, &xyz(), at(0));
    assert_eq!(
        messages(&with(vec![alias_fact("a1", &xyz(), &xyz(), at(0))])),
        ["XYZ can't be an alias of itself"]
    );
    assert_eq!(
        messages(&with(vec![
            to_xyz.clone(),
            alias_fact("a2", &old, &abc(), at(0))
        ])),
        ["XYZ-old has two aliases"]
    );
    assert_eq!(
        messages(&with(vec![
            alias_fact("a1", &a("P"), &a("Q"), at(0)),
            alias_fact("a2", &a("Q"), &a("P"), at(0)),
        ])),
        [
            "P's alias leads back through a cycle",
            "Q's alias leads back through a cycle",
            "unknown asset Q",
            "unknown asset P",
        ]
    );
    assert_eq!(
        messages(&with(vec![alias_fact("a1", &old, &a("NOPE"), at(0))])),
        ["unknown asset NOPE"]
    );
    let exchange = |kind, give: AssetId, get: AssetId| Fact {
        id: id("w".into()),
        occurred_at: at(10),
        source: "test".into(),
        source_sequence: None,
        body: Body::Exchange(Exchange {
            account: account(0),
            give: Amount {
                asset: give,
                qty: whole(1),
            },
            get: Amount {
                asset: get,
                qty: whole(1),
            },
            fee: None,
            valuation: None,
            kind,
        }),
    };
    assert_eq!(
        messages(&with(vec![
            to_xyz.clone(),
            exchange(ExchangeKind::Wrap, old.clone(), xyz())
        ])),
        ["a wrap or migration must change the asset once aliases are applied"]
    );
    // A trade may give and get one asset: it disposes and reacquires.
    compute(&with(vec![
        to_xyz.clone(),
        exchange(ExchangeKind::Trade, old.clone(), xyz()),
    ]))
    .expect("a trade of one asset");
    let mut price = observation_of(&old, &xyz());
    price.id = id("o".into());
    assert_eq!(
        messages(&with(vec![to_xyz.clone(), price])),
        ["a price must quote another asset once aliases are applied"]
    );
    // The book's reporting currency is read through the aliases, and needs no info of its own.
    let mut usd_old = with(vec![alias_fact("a1", &old_name(&usd()), &usd(), at(0))]);
    usd_old.book.reporting_currency = old_name(&usd());
    assert_eq!(compute(&usd_old).expect("valid").checkpoint.currency, usd());
    // A checkpoint computed under no alias can't resume under one, nor the other way round.
    let buy = exchange(ExchangeKind::Trade, usd(), old.clone());
    let apart = with(vec![buy.clone(), old_info(&xyz(), 0)]);
    let merged = with(vec![buy, old_info(&xyz(), 0), to_xyz]);
    let mut resumed = merged.clone();
    resumed.checkpoint = Some(compute(&apart).expect("valid").checkpoint);
    assert_eq!(
        messages(&resumed),
        [
            "the checkpoint holds XYZ-old under another alias",
            // Its lots are in XYZ-old, no longer an asset of its own.
            "the checkpoint holds unknown asset XYZ-old",
        ]
    );
    let mut resumed = apart;
    resumed.checkpoint = Some(compute(&merged).expect("valid").checkpoint);
    assert_eq!(
        messages(&resumed),
        ["the checkpoint holds XYZ-old under another alias"]
    );
}

/// One unit of `asset` worth 1.00 of `quote`, for no event.
fn observation_of(asset: &AssetId, quote: &AssetId) -> Fact {
    Fact {
        id: id("o".into()),
        occurred_at: at(10),
        source: "test".into(),
        source_sequence: None,
        body: Body::PriceObservation {
            asset: asset.clone(),
            quote: quote.clone(),
            price: cents(100),
            observer: Observer::Oracle,
            for_event: None,
        },
    }
}

/// A history as `closed` gives it, with retraction chains among its facts and elections,
/// recorded on time or late like any fact, but never before what they name: `ledger` records an
/// election only of a period it holds, and a retraction only of a fact it holds.
fn known_history(
    ops: &[Op],
    elections: Vec<Fact>,
    picks: &[(prop::sample::Index, usize, usize)],
    end: usize,
    late: &[bool],
    dismissed: &[bool],
    reopen: bool,
) -> Closed {
    let mut base = facts(ops);
    base.extend(elections);
    let (retracts, _) = retractions(&base, picks);
    base.extend(retracts);
    let mut c = closed(&base, end, late, dismissed, reopen);
    // In fact order, so a chain's retractions follow what they name.
    for f in &base {
        let named = match &f.body {
            Body::Retract { fact, .. } => fact,
            Body::MethodElection { from_period, .. } => from_period,
            _ => continue,
        };
        let after = c.recorded[named].clone();
        let own = c.recorded.get_mut(&f.id).expect("recorded");
        if *own < after {
            *own = after;
        }
    }
    c
}

/// A time to know the books at: half the time exactly when something was recorded (`closed`
/// records at 500, 1000, 1500, 2000 and 3000), so a fact recorded exactly then is tested.
fn known_time() -> impl Strategy<Value = usize> {
    prop_oneof![
        prop::sample::select(vec![0usize, 500, 1000, 1500, 2000, 3000]),
        0usize..3500,
    ]
}

/// A result's checkpoint as made under `known`: everything else the same.
fn as_known(mut r: ComputeResult, known: &Timestamp) -> ComputeResult {
    r.checkpoint.known_as_of = Some(known.clone());
    r
}

fn known_run(
    method: Method,
    c: &Closed,
    known: Option<Timestamp>,
    as_of: Option<Timestamp>,
) -> ComputeResult {
    let mut req = request(method, c.facts.clone());
    req.recorded_at = with_infos(c.recorded.clone());
    req.known_as_of = known;
    req.as_of = as_of;
    compute(&req).expect("generated input is valid")
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// The book as known at k is exactly the facts recorded by k, sent alone (§13): a close,
    /// a dismissal or a retraction recorded later doesn't count, and what it would hold, carry
    /// or withdraw counts as it did then.
    #[test]
    fn as_known_is_the_facts_recorded_by_then(
        (ops, elections, picks) in history(None, true, true).prop_flat_map(|ops| {
            let n = ops.len();
            (Just(ops), elections(n, &METHODS), picks_of_retractions(n))
        }),
        method in method(),
        end in 1usize..420,
        late in prop::collection::vec(any::<bool>(), 130),
        dismissed in prop::collection::vec(any::<bool>(), 130),
        reopen in any::<bool>(),
        known in known_time(),
    ) {
        let c = known_history(&ops, elections, &picks, end, &late, &dismissed, reopen);
        let known = at(known);
        let got = known_run(method, &c, Some(known.clone()), None);
        let recorded = with_infos(c.recorded.clone());
        let sent: Vec<Fact> = c
            .facts
            .iter()
            .filter(|f| recorded[&f.id] <= known)
            .cloned()
            .collect();
        let mut alone = request(method, sent);
        alone.recorded_at = recorded;
        let want = compute(&alone).expect("generated input is valid");
        prop_assert_eq!(got, as_known(want, &known));
    }

    /// Closed books stay as they were closed whatever is learned later (§13): up to the
    /// period's end, the book as known at any time after the close is the book as known at the
    /// close, but for `held_for_review`, and for `overlapping_periods` at a period recorded
    /// later (a period is never late: it changes no number, and its own error isn't hidden).
    #[test]
    fn closed_books_are_as_known_at_the_close(
        (ops, elections, picks) in history(None, true, true).prop_flat_map(|ops| {
            let n = ops.len();
            (Just(ops), elections(n, &METHODS), picks_of_retractions(n))
        }),
        method in method(),
        end in 1usize..420,
        late in prop::collection::vec(any::<bool>(), 130),
        dismissed in prop::collection::vec(any::<bool>(), 130),
        known in 1000usize..3500,
    ) {
        let c = known_history(&ops, elections, &picks, end, &late, &dismissed, false);
        let before = Some(at(end - 1));
        let got = known_run(method, &c, Some(at(known)), before.clone());
        let want = known_run(method, &c, Some(at(1000)), before);
        prop_assert_eq!(got.realizations, want.realizations);
        prop_assert_eq!(got.income, want.income);
        prop_assert_eq!(got.expenses, want.expenses);
        prop_assert_eq!(got.open, want.open);
        let later = |d: &zeretra_cost_basis_core::Diagnostic| {
            d.kind == DiagnosticKind::OverlappingPeriods && c.recorded[&d.at] > at(1000)
        };
        let rest = |d: Vec<zeretra_cost_basis_core::Diagnostic>| -> Vec<_> {
            d.into_iter()
                .filter(|d| d.kind != DiagnosticKind::HeldForReview && !later(d))
                .collect()
        };
        prop_assert_eq!(rest(got.diagnostics), rest(want.diagnostics));
    }

    /// Resuming equals computing from zero as known at any time (§14.5), with closes, held,
    /// carried and withdrawn facts, cut anywhere.
    #[test]
    fn resume_equals_full_as_known(
        (ops, elections, picks) in history(None, true, true).prop_flat_map(|ops| {
            let n = ops.len();
            (Just(ops), elections(n, &METHODS), picks_of_retractions(n))
        }),
        method in method(),
        end in 1usize..420,
        late in prop::collection::vec(any::<bool>(), 130),
        dismissed in prop::collection::vec(any::<bool>(), 130),
        reopen in any::<bool>(),
        known in known_time(),
        cut_picks in prop::collection::vec(any::<prop::sample::Index>(), 1..4),
        minimal in any::<bool>(),
    ) {
        let c = known_history(&ops, elections, &picks, end, &late, &dismissed, reopen);
        let known = Some(at(known));
        let full = known_run(method, &c, known.clone(), None);
        let pieces = in_pieces_known(
            method, &c.facts, &c.recorded, &cuts(&ops, &cut_picks), minimal, known,
        );
        prop_assert_eq!(pieces, full);
    }
}

/// A checkpoint holds only what was known by its own `known_as_of`, so it resumes under no
/// other; and as known then, a fact with no `recorded_at` can't be judged.
#[test]
fn known_as_of_is_checked() {
    let facts = infos();
    let recorded: BTreeMap<FactId, Timestamp> =
        facts.iter().map(|f| (f.id.clone(), at(5))).collect();
    let made = |known: Option<Timestamp>| {
        let mut req = request(Method::Fifo, facts.clone());
        req.recorded_at = recorded.clone();
        req.known_as_of = known;
        compute(&req).expect("valid").checkpoint
    };
    let resume = |from: Checkpoint, known: Option<Timestamp>| {
        let mut req = request(Method::Fifo, facts.clone());
        req.recorded_at = recorded.clone();
        req.known_as_of = known;
        req.checkpoint = Some(from);
        compute(&req)
    };
    let refused = |r: Result<ComputeResult, Vec<InputError>>| {
        r.unwrap_err()
            .iter()
            .any(|e| e.message == "the checkpoint is from another known_as_of")
    };
    assert!(refused(resume(made(Some(at(10))), None)));
    assert!(refused(resume(made(None), Some(at(10)))));
    assert!(refused(resume(made(Some(at(10))), Some(at(11)))));
    assert!(resume(made(Some(at(10))), Some(at(10))).is_ok());
    let unrecorded = facts.last().expect("infos").id.clone();
    let mut req = request(Method::Fifo, facts.clone());
    req.recorded_at = recorded.clone();
    req.recorded_at.remove(&unrecorded);
    req.known_as_of = Some(at(10));
    let errors = compute(&req).unwrap_err();
    assert_eq!(
        errors,
        vec![InputError {
            at: Some(unrecorded),
            message: "no recorded_at, and known_as_of is given".into(),
        }]
    );
}
